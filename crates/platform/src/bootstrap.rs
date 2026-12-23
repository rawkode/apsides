//! Prepare a cluster for a program's deployments.
//!
//! This is the platform administrator's half of the protocol: what
//! `aps deploy` trusts but may not change. Running it approves the program's
//! permissions, so it reports every change and writes nothing unless told to.
//! Running it again updates what depends on the program and leaves the rest.
use crate::bootstrap_access::{LiveRelease, Rules, deployer_rules, subject_role};
use crate::proxy_stage::ProxyPolicy;
use crate::{
    ADMIN_IMAGE, DEPLOYMENT_IDENTITY_SCHEMA_V2, DeploymentIdentity, ENVOY_IMAGE,
    MAX_PROXY_LEDGER_BYTES, NamespaceRegistry, PlatformClient, PolicyState,
    REGISTRY_AUTHORITY_NAMESPACE, REGISTRY_AUTHORITY_SCHEMA_VERSION, RegistryAuthority, Result,
    SCHEMA_VERSION, Versioned, envoy_configuration, invalid, registry_authority_name,
};
use compiler_core::{
    Capability, CompiledPlan, PermissionCeiling, canonical_bytes, digest, validate_ceiling,
};
use deploy::Phase;
use k8s_openapi::{
    ByteString,
    api::{
        authentication::v1::{TokenRequest, TokenRequestSpec},
        core::v1::ServiceAccount,
    },
};
use kube::{
    Api,
    api::{ApiResource, DeleteParams, DynamicObject, ListParams, PostParams, Preconditions},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const CREDENTIAL_SECONDS: i64 = 900;
const DAY_SECONDS: i64 = 86_400;

/// Who may start deployments, as the API server names them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "name")]
pub enum DeploymentSubject {
    User(String),
    Group(String),
}

/// What the administrator approves for one program.
pub struct Bootstrap<'a> {
    pub plan: &'a CompiledPlan,
    /// The release verifier's policy, stored as given.
    pub trust_policy: &'a Value,
    pub subject: &'a DeploymentSubject,
    /// Identity of the node image the administrator qualified.
    pub node_image_digest: &'a str,
    /// Digest of the evidence that qualified the proxy's environment.
    pub environment_digest: &'a str,
    pub certificate_days: u16,
    /// Absent keeps the references already approved.
    pub image_pull_secrets: Option<&'a [String]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BootstrapAction {
    Create,
    Update,
    Delete,
    Unchanged,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapChange {
    pub action: BootstrapAction,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapReport {
    pub changes: Vec<BootstrapChange>,
    pub subject: DeploymentSubject,
    pub policy: PolicyState,
    /// The policy change stops the running controller from writing until the
    /// next deployment commits.
    pub pauses_running_controller: bool,
}

/// Whether an existing object may be brought in line with the program.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Existing {
    Keep,
    Update,
}

struct Object {
    api_version: &'static str,
    kind: &'static str,
    plural: &'static str,
    namespace: Option<String>,
    name: String,
    content: BTreeMap<&'static str, Value>,
}

impl Object {
    fn core(kind: &'static str, plural: &'static str, namespace: Option<&str>, name: &str) -> Self {
        Self {
            api_version: "v1",
            kind,
            plural,
            namespace: namespace.map(str::to_owned),
            name: name.to_owned(),
            content: BTreeMap::new(),
        }
    }

    fn with(mut self, field: &'static str, value: Value) -> Self {
        self.content.insert(field, value);
        self
    }

    fn state(namespace: &str, name: &str, value: &impl Serialize) -> Result<Self> {
        let encoded = String::from_utf8(canonical_bytes(value)?)
            .map_err(|_| invalid("bootstrap state is not UTF-8"))?;
        if encoded.len() > crate::MAX_STATE_BYTES {
            return Err(invalid("bootstrap state exceeds 512 KiB"));
        }
        Ok(Self::core("ConfigMap", "configmaps", Some(namespace), name)
            .with("data", json!({"state.json": encoded})))
    }
}

/// Applies or only plans changes, in the order they are asked for.
struct Writer<'a> {
    platform: &'a PlatformClient,
    apply: bool,
    /// A deployment is unfinished, so nothing it was planned against may move.
    pending: bool,
    changes: Vec<BootstrapChange>,
}

impl Writer<'_> {
    /// Returns the live object, or none when it is only planned.
    async fn ensure(
        &mut self,
        desired: Object,
        existing: Existing,
    ) -> Result<Option<DynamicObject>> {
        let (group, version) = desired
            .api_version
            .split_once('/')
            .unwrap_or(("", desired.api_version));
        let resource = ApiResource {
            group: group.into(),
            version: version.into(),
            api_version: desired.api_version.into(),
            kind: desired.kind.into(),
            plural: desired.plural.into(),
        };
        let client = self.platform.client.clone();
        let api: Api<DynamicObject> = match &desired.namespace {
            Some(namespace) => Api::namespaced_with(client, namespace, &resource),
            None => Api::all_with(client, &resource),
        };
        let live = api.get_opt(&desired.name).await?;
        let (action, object) = match live {
            None => {
                let mut object = DynamicObject::new(&desired.name, &resource);
                object.metadata.namespace.clone_from(&desired.namespace);
                object.data = json!(desired.content);
                let created = if self.apply {
                    Some(api.create(&PostParams::default(), &object).await?)
                } else {
                    None
                };
                (BootstrapAction::Create, created)
            }
            Some(live) if live.metadata.deletion_timestamp.is_some() => {
                return Err(invalid("a bootstrap object is being deleted"));
            }
            Some(live)
                if existing == Existing::Keep
                    || desired
                        .content
                        .iter()
                        .all(|(field, value)| live.data.get(field) == Some(value)) =>
            {
                (BootstrapAction::Unchanged, Some(live))
            }
            Some(_) if self.pending => {
                return Err(invalid(
                    "an unfinished deployment depends on the current approval; finish it with the same release first",
                ));
            }
            Some(mut live) => {
                for (field, value) in &desired.content {
                    live.data[*field] = value.clone();
                }
                // The PUT carries the resourceVersion that was read.
                let live = if self.apply {
                    api.replace(&desired.name, &PostParams::default(), &live)
                        .await?
                } else {
                    live
                };
                (BootstrapAction::Update, Some(live))
            }
        };
        self.changes.push(BootstrapChange {
            action,
            kind: desired.kind,
            namespace: desired.namespace,
            name: desired.name,
        });
        Ok(object)
    }

    /// Delete the deployer's access to namespaces neither release uses.
    async fn withdraw(&mut self, name: &str, granted: &BTreeMap<String, Rules>) -> Result<()> {
        for (kind, plural) in NAMESPACED_ACCESS {
            let resource = ApiResource {
                group: "rbac.authorization.k8s.io".into(),
                version: "v1".into(),
                api_version: "rbac.authorization.k8s.io/v1".into(),
                kind: kind.into(),
                plural: plural.into(),
            };
            let client = &self.platform.client;
            let everywhere: Api<DynamicObject> = Api::all_with(client.clone(), &resource);
            let named = ListParams::default().fields(&format!("metadata.name={name}"));
            for object in everywhere.list(&named).await? {
                let Some(namespace) = object.metadata.namespace else {
                    continue;
                };
                if granted.contains_key(&namespace) {
                    continue;
                }
                if self.apply {
                    let api: Api<DynamicObject> =
                        Api::namespaced_with(client.clone(), &namespace, &resource);
                    let exact = DeleteParams {
                        preconditions: Some(Preconditions {
                            uid: object.metadata.uid,
                            resource_version: object.metadata.resource_version,
                        }),
                        ..DeleteParams::default()
                    };
                    api.delete(name, &exact).await?;
                }
                self.changes.push(BootstrapChange {
                    action: BootstrapAction::Delete,
                    kind,
                    namespace: Some(namespace),
                    name: name.to_owned(),
                });
            }
        }
        Ok(())
    }

    async fn role(
        &mut self,
        namespace: &str,
        name: &str,
        rules: &Rules,
        subject: &Value,
    ) -> Result<()> {
        let (kind, plural, binding, bindings) = if namespace.is_empty() {
            (
                "ClusterRole",
                "clusterroles",
                "ClusterRoleBinding",
                "clusterrolebindings",
            )
        } else {
            ("Role", "roles", "RoleBinding", "rolebindings")
        };
        let object = |kind, plural| Object {
            api_version: "rbac.authorization.k8s.io/v1",
            ..Object::core(
                kind,
                plural,
                Some(namespace).filter(|namespace| !namespace.is_empty()),
                name,
            )
        };
        self.ensure(
            object(kind, plural).with("rules", json!(rules)),
            Existing::Update,
        )
        .await?;
        self.ensure(
            object(binding, bindings)
                .with(
                    "roleRef",
                    json!({"apiGroup": "rbac.authorization.k8s.io", "kind": kind, "name": name}),
                )
                .with("subjects", json!([subject])),
            Existing::Update,
        )
        .await?;
        Ok(())
    }
}

/// Namespaces' roles and bindings, the binding first so access ends at once.
const NAMESPACED_ACCESS: [(&str, &str); 2] = [("RoleBinding", "rolebindings"), ("Role", "roles")];

fn uid(object: Option<&DynamicObject>) -> Option<&str> {
    object.and_then(|object| object.metadata.uid.as_deref())
}

impl PlatformClient {
    /// Report, and with `apply` make, the changes that let `aps deploy` run
    /// the program. This client must hold cluster administration and the
    /// stores deployments use.
    /// # Errors
    /// Rejects a foreign scope, invalid approval values, an unfinished
    /// deployment, and a registry that needs explicit recovery.
    pub async fn bootstrap(&self, request: &Bootstrap<'_>, apply: bool) -> Result<BootstrapReport> {
        let domain = &request.plan.ir.domain;
        self.check_request(request)?;
        let control = self.control_namespace.as_str();
        let mut writer = Writer {
            platform: self,
            apply,
            pending: false,
            changes: Vec::new(),
        };
        let registry = self.existing_registry(&domain.id).await?;
        let live = match &registry {
            Some(registry) => {
                writer.pending = registry.value.transitions.values().any(|stored| {
                    stored.domain_id() == domain.id && stored.record.phase != Phase::Committed
                });
                self.load_active_review_metadata(
                    &domain.id,
                    &registry.uid,
                    &registry.resource_version,
                )
                .await?
                .map(|metadata| LiveRelease::new(&metadata))
            }
            None => None,
        };
        let namespaces = request
            .plan
            .capabilities
            .iter()
            .map(|capability| capability.namespace.as_str())
            .chain([control, REGISTRY_AUTHORITY_NAMESPACE, &domain.namespace])
            .filter(|namespace| !namespace.is_empty())
            .collect::<BTreeSet<_>>();
        for namespace in &namespaces {
            writer
                .ensure(
                    Object::core("Namespace", "namespaces", None, namespace),
                    Existing::Keep,
                )
                .await?;
        }
        let name = |kind: &str| format!("apsides-{kind}-{}", domain.id);
        writer
            .ensure(
                Object::state(control, &name("trust"), request.trust_policy)?,
                Existing::Update,
            )
            .await?;
        let current = self.current_state::<PolicyState>(&name("policy")).await?;
        let policy = approved_policy(request, live.as_ref(), current.as_ref())?;
        writer
            .ensure(
                Object::state(control, &name("policy"), &policy)?,
                Existing::Update,
            )
            .await?;
        writer
            .ensure(
                Object::state(control, &name("proxy-policy"), &proxy_policy(request)?)?,
                Existing::Update,
            )
            .await?;
        self.ensure_registry(&mut writer, &domain.id, registry.is_some())
            .await?;
        self.ensure_identity(&mut writer, request, live.as_ref())
            .await?;
        Ok(BootstrapReport {
            pauses_running_controller: live.is_some()
                && current.is_some_and(|current| current != policy),
            changes: writer.changes,
            subject: request.subject.clone(),
            policy,
        })
    }

    fn check_request(&self, request: &Bootstrap<'_>) -> Result<()> {
        let domain = &request.plan.ir.domain;
        let (DeploymentSubject::User(subject) | DeploymentSubject::Group(subject)) =
            request.subject;
        if domain.control_namespace != self.control_namespace
            || domain.namespace != self.workload_namespace
            || domain.cluster_binding != self.cluster_binding
        {
            return Err(invalid("bootstrap scope differs from the program"));
        }
        if subject.is_empty() || subject.chars().any(char::is_control) {
            return Err(invalid("the deployment subject has no usable name"));
        }
        if matches!(
            subject.as_str(),
            "system:anonymous" | "system:unauthenticated" | "system:authenticated"
        ) {
            return Err(invalid("the deployment subject must be one CI identity"));
        }
        if !crate::valid_digest(request.node_image_digest)
            || !crate::valid_digest(request.environment_digest)
        {
            return Err(invalid("qualification requires SHA-256 digests"));
        }
        if !(1..=365).contains(&request.certificate_days) {
            return Err(invalid("certificate lifetime must be 1 to 365 days"));
        }
        validate_ceiling(request.plan, &ceiling(request.plan))?;
        Ok(())
    }

    /// The initialised registry, or none before the first bootstrap completes.
    async fn existing_registry(
        &self,
        domain: &str,
    ) -> Result<Option<Versioned<NamespaceRegistry>>> {
        let api: Api<k8s_openapi::api::core::v1::ConfigMap> =
            Api::namespaced(self.client.clone(), &self.control_namespace);
        let name = format!("apsides-registry-{}", self.workload_namespace);
        let initialised = api
            .get_opt(&name)
            .await?
            .is_some_and(|object| object.data.is_some_and(|data| !data.is_empty()));
        if !initialised {
            return Ok(None);
        }
        let registry = self.load_registry().await?;
        if !registry.value.histories.contains_key(domain) {
            return Err(invalid(
                "another program already owns this workload namespace's registry",
            ));
        }
        Ok(Some(registry))
    }

    async fn current_state<T: serde::de::DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let api: Api<k8s_openapi::api::core::v1::ConfigMap> =
            Api::namespaced(self.client.clone(), &self.control_namespace);
        api.get_opt(name)
            .await?
            .map(|object| Ok(crate::store::decode_state::<T>(&object)?.value))
            .transpose()
    }

    /// The empty registry and the anchor that names its UID. An existing
    /// anchor is never moved: a different registry needs explicit recovery.
    async fn ensure_registry(
        &self,
        writer: &mut Writer<'_>,
        domain: &str,
        initialised: bool,
    ) -> Result<()> {
        let control = &self.control_namespace;
        let workload = &self.workload_namespace;
        let registry = writer
            .ensure(
                Object::core(
                    "ConfigMap",
                    "configmaps",
                    Some(control),
                    &format!("apsides-registry-{workload}"),
                ),
                Existing::Keep,
            )
            .await?;
        let registry_uid = uid(registry.as_ref()).unwrap_or_default().to_owned();
        let anchor = RegistryAuthority {
            schema_version: REGISTRY_AUTHORITY_SCHEMA_VERSION.into(),
            registry_uid: registry_uid.clone(),
            cluster_binding: self.cluster_binding.clone(),
            control_namespace: control.clone(),
            workload_namespace: workload.clone(),
        };
        let desired = Object::state(
            REGISTRY_AUTHORITY_NAMESPACE,
            &registry_authority_name(control, workload)?,
            &anchor,
        )?;
        let expected = desired.content.get("data").cloned();
        let live = writer.ensure(desired, Existing::Keep).await?;
        if live.is_some_and(|live| live.data.get("data") != expected.as_ref()) {
            return Err(invalid(
                "the registry was deleted or replaced after its authority was recorded; explicit recovery required",
            ));
        }
        if writer.apply && !initialised {
            let version = registry
                .and_then(|registry| registry.metadata.resource_version)
                .unwrap_or_default();
            self.bootstrap_registry(&registry_uid, &version, &[domain.to_owned()])
                .await?;
        }
        Ok(())
    }

    /// The identity a deployment runs as, what it may do, and who may use it.
    async fn ensure_identity(
        &self,
        writer: &mut Writer<'_>,
        request: &Bootstrap<'_>,
        live: Option<&LiveRelease>,
    ) -> Result<()> {
        let domain = &request.plan.ir.domain;
        let control = self.control_namespace.as_str();
        let deployer = format!("apsides-deployer-{}", domain.id);
        let account = writer
            .ensure(
                Object::core(
                    "ServiceAccount",
                    "serviceaccounts",
                    Some(control),
                    &deployer,
                )
                .with("automountServiceAccountToken", json!(false)),
                Existing::Keep,
            )
            .await?;
        let binding = writer
            .ensure(
                Object::core("Secret", "secrets", Some(control), &deployer)
                    .with("type", json!("Opaque"))
                    .with("immutable", json!(true)),
                Existing::Keep,
            )
            .await?;
        if request.plan.ir.inputs.iter().any(|input| input.sensitive) {
            writer
                .ensure(rollout_key(control, &domain.id)?, Existing::Keep)
                .await?;
        }
        let name = format!("apsides-deploy-identity-{}", domain.id);
        let current = self.current_state::<DeploymentIdentity>(&name).await?;
        let audience = if account.is_some() {
            self.default_audience(&deployer).await?
        } else {
            String::new()
        };
        let identity = DeploymentIdentity {
            schema_version: DEPLOYMENT_IDENTITY_SCHEMA_V2.into(),
            domain_id: domain.id.clone(),
            cluster_binding: domain.cluster_binding.clone(),
            service_account_name: deployer.clone(),
            service_account_uid: uid(account.as_ref()).unwrap_or_default().into(),
            binding_secret_name: deployer.clone(),
            binding_secret_uid: uid(binding.as_ref()).unwrap_or_default().into(),
            audience,
            lifetime_seconds: CREDENTIAL_SECONDS,
            // Preview is a separate approval, which this does not withdraw.
            preview: current.and_then(|identity| identity.preview),
        };
        writer
            .ensure(Object::state(control, &name, &identity)?, Existing::Update)
            .await?;
        let subject = json!({"kind": "ServiceAccount", "name": deployer, "namespace": control});
        let granted = deployer_rules(request.plan, live)?;
        writer.withdraw(&deployer, &granted).await?;
        for (namespace, rules) in granted {
            writer.role(&namespace, &deployer, &rules, &subject).await?;
        }
        let (rules, subject) = subject_role(&domain.id, &deployer, request.subject);
        writer
            .role(
                control,
                &format!("apsides-deploy-{}", domain.id),
                &rules,
                &subject,
            )
            .await
    }

    /// The audience this API server gives and accepts by default, which
    /// distributions set differently.
    async fn default_audience(&self, account: &str) -> Result<String> {
        let api: Api<ServiceAccount> =
            Api::namespaced(self.client.clone(), &self.control_namespace);
        let request = TokenRequest {
            spec: Some(TokenRequestSpec {
                expiration_seconds: Some(600),
                ..TokenRequestSpec::default()
            }),
            ..TokenRequest::default()
        };
        api.create_token_request(account, &PostParams::default(), &request)
            .await?
            .spec
            .and_then(|spec| spec.audiences.into_iter().flatten().next())
            .filter(|audience| !audience.is_empty())
            .ok_or_else(|| invalid("the API server names no default token audience"))
    }
}

/// A ceiling allowing exactly the plan's capabilities, gaps and risks.
fn ceiling(plan: &CompiledPlan) -> PermissionCeiling {
    let sorted = |values: &[String]| {
        let mut values = values.to_vec();
        values.sort();
        values
    };
    let domain = &plan.ir.domain;
    PermissionCeiling {
        policy_ref: domain.policy_ref.clone(),
        domain_id: domain.id.clone(),
        cluster_binding: domain.cluster_binding.clone(),
        workload_namespace: domain.namespace.clone(),
        control_namespace: domain.control_namespace.clone(),
        capabilities: plan.capabilities.clone(),
        accepted_enforcement_gaps: sorted(&plan.enforcement_gaps),
        accepted_indirect_risks: sorted(&plan.indirect_risks),
    }
}

/// The policy approving `request`'s program, and the deletion of what the live
/// release declares and it no longer does.
fn approved_policy(
    request: &Bootstrap<'_>,
    live: Option<&LiveRelease>,
    current: Option<&PolicyState>,
) -> Result<PolicyState> {
    let runtime = ceiling(request.plan);
    let kept = request
        .plan
        .ir
        .resources
        .iter()
        .map(deploy::resource_identity)
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    let mut cleanup = runtime.clone();
    for (identity, deletable) in live.into_iter().flat_map(|live| &live.objects) {
        if *deletable && !kept.contains(identity) {
            cleanup
                .capabilities
                .extend(["get", "delete"].map(|verb| Capability {
                    namespace: identity.namespace.clone(),
                    api_group: identity.api_group.clone(),
                    resource: identity.resource.clone(),
                    subresource: None,
                    verb: verb.into(),
                    names: vec![identity.name.clone()],
                }));
        }
    }
    let image_pull_secrets = request.image_pull_secrets.map_or_else(
        || current.map_or_else(Vec::new, |current| current.image_pull_secrets.clone()),
        <[String]>::to_vec,
    );
    // The running controller is bound to the exact policy it was deployed
    // under. Deletions approved for a finished upgrade are left in place, so
    // that running this again changes nothing and pauses nothing.
    if let Some(current) = current
        && current.runtime_ceiling == runtime
        && current.image_pull_secrets == image_pull_secrets
        && cleanup
            .capabilities
            .iter()
            .all(|needed| current.cleanup_ceiling.capabilities.contains(needed))
    {
        return Ok(current.clone());
    }
    let policy = PolicyState {
        image_pull_secrets,
        schema_version: SCHEMA_VERSION.into(),
        runtime_ceiling: runtime,
        cleanup_ceiling: cleanup,
    };
    policy.validate_image_pull_secrets()?;
    Ok(policy)
}

fn proxy_policy(request: &Bootstrap<'_>) -> Result<ProxyPolicy> {
    let domain = &request.plan.ir.domain;
    Ok(ProxyPolicy {
        schema_version: SCHEMA_VERSION.into(),
        domain_id: domain.id.clone(),
        cluster_binding: domain.cluster_binding.clone(),
        envoy_image: ENVOY_IMAGE.into(),
        admin_image: ADMIN_IMAGE.into(),
        configuration_template_digest: digest(&envoy_configuration("qualified-template")?)?,
        environment_qualification_digest: request.environment_digest.into(),
        node_image_digest: request.node_image_digest.into(),
        certificate_lifetime_seconds: i64::from(request.certificate_days) * DAY_SECONDS,
        max_ledger_bytes: MAX_PROXY_LEDGER_BYTES,
    })
}

fn rollout_key(namespace: &str, domain: &str) -> Result<Object> {
    let mut key = [0_u8; 32];
    rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut key)
        .map_err(|_| invalid("cannot generate a rollout key"))?;
    let mut id = [0_u8; 8];
    rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut id)
        .map_err(|_| invalid("cannot generate a rollout key"))?;
    let id = format!("key-{:016x}", u64::from_be_bytes(id));
    Ok(Object::core(
        "Secret",
        "secrets",
        Some(namespace),
        &format!("apsides-rollout-key-{domain}"),
    )
    .with("type", json!("Opaque"))
    .with(
        "data",
        json!({"key": ByteString(key.to_vec()), "keyId": ByteString(id.into_bytes())}),
    ))
}

#[cfg(test)]
#[path = "bootstrap_tests.rs"]
mod tests;
