//! Any Kubernetes type compiles, and what it could do is reported.
use compiler_core::*;
use serde_json::{Value, json};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const RBAC: &str = "rbac.authorization.k8s.io/v1";

fn resource(api_version: &str, kind: &str, plural: &str, name: &str, body: &Value) -> Value {
    let cluster = body.get("clusterScoped").is_some();
    let mut desired = json!({"apiVersion":api_version,"kind":kind,"metadata":{"name":name}});
    if !cluster {
        desired["metadata"]["namespace"] = json!("workload");
    }
    if let Some(fields) = body.as_object() {
        for (key, value) in fields.iter().filter(|(key, _)| *key != "clusterScoped") {
            desired[key] = value.clone();
        }
    }
    let mut value = json!({
        "id":format!("{}-{}", kind.to_lowercase(), name.replace([':', '.'], "-")),
        "apiVersion":api_version,"kind":kind,
        "apiResource":{"plural":plural,"scope":if cluster {"Cluster"} else {"Namespaced"},
            "schemaSha256":format!("sha256:{}", "a".repeat(64))},
        "name":name,"desired":desired,"lifecycle":{"deletionPolicy":"orphan"},
        "source":{"file":"controller.ts","line":1,"column":1}
    });
    if !cluster {
        value["namespace"] = json!("workload");
    }
    value
}

fn program(resources: &[Value]) -> Value {
    json!({
        "schemaVersion":IR_SCHEMA,
        "domain":{"id":"example","namespace":"workload","controlNamespace":"apsides-system",
            "clusterBinding":"test-cluster","policyRef":"platform/example","enforcement":"api-bound",
            "minKubernetesVersion":"1.34","budgets":{"maxResources":64,"maxInputs":64,
                "maxReactions":64,"maxObjectBytes":262_144,"maxQueueDepth":128,"maxConcurrentRequests":4}},
        "resources":resources,"inputs":[],"reactions":[],"handlers":[],"outputs":[],
        "provenance":{"compiler":"apsides/0.1","inputs":[{"path":"controller.ts","sha256":"0".repeat(64)}]}
    })
}

fn compile(resources: &[Value]) -> TestResult<CompiledPlan> {
    Ok(parse_and_validate(&program(resources).to_string())?)
}

fn pod(security: &Value) -> Value {
    json!({"containers":[{"name":"agent","image":format!("example.invalid/agent@sha256:{}", "0".repeat(64)),
        "securityContext":security}]})
}

fn template(pod: &Value) -> Value {
    json!({"metadata":{"labels":{"app":"agent"}},"spec":pod})
}

fn observer_rules() -> Value {
    json!([{"apiGroups":["","apps"],"resources":["pods/log","deployments"],"verbs":["get","list"]}])
}

fn grants(plan: &CompiledPlan, verb: &str, resource: &str, names: &[&str]) -> bool {
    plan.capabilities
        .iter()
        .any(|c| c.verb == verb && c.resource == resource && c.names == names)
}

fn has_risk(plan: &CompiledPlan, risk: &str) -> bool {
    plan.indirect_risks.iter().any(|value| value == risk)
}

#[test]
fn autoscaler_versions_keep_their_schema_and_share_one_rest_identity() -> TestResult {
    let autoscaler = |version: &str, name: &str| {
        resource(
            version,
            "HorizontalPodAutoscaler",
            "horizontalpodautoscalers",
            name,
            &json!({"spec":{"maxReplicas":4,"scaleTargetRef":{
                "apiVersion":"apps/v1","kind":"Deployment","name":name
            }}}),
        )
    };
    let mut v1 = autoscaler("autoscaling/v1", "cpu");
    let mut v2 = autoscaler("autoscaling/v2", "memory");
    v1["desired"]["spec"]["targetCPUUtilizationPercentage"] = json!(75);
    v2["desired"]["spec"]["metrics"] = json!([{"type":"Resource","resource":{
        "name":"memory","target":{"type":"Utilization","averageUtilization":75}
    }}]);
    let plan = compile(&[v1.clone(), v2.clone()])?;
    assert!(!has_risk(&plan, "opaque-custom-resource-effects"));
    for name in ["cpu", "memory"] {
        assert!(grants(&plan, "patch", "horizontalpodautoscalers", &[name]));
    }

    let mut duplicate = autoscaler("autoscaling/v2", "cpu");
    duplicate["id"] = json!("second-owner");
    assert!(compile(&[v1.clone(), duplicate]).is_err());
    let mut alias = v1.clone();
    alias["apiResource"]["plural"] = json!("other");
    assert!(compile(&[alias]).is_err());
    assert!(compile(&[autoscaler("autoscaling/v3", "future")]).is_err());
    for (mut wrong, version) in [(v1, "autoscaling/v2"), (v2, "autoscaling/v1")] {
        wrong["apiVersion"] = json!(version);
        wrong["desired"]["apiVersion"] = json!(version);
        assert!(compile(&[wrong]).is_err());
    }
    Ok(())
}

#[test]
fn every_kind_that_runs_pods_reports_the_same_risks() -> TestResult {
    let privileged = pod(&json!({"privileged":true}));
    let selector = json!({"matchLabels":{"app":"agent"}});
    let job = json!({"template":template(&privileged)});
    for (api_version, kind, plural, body) in [
        ("v1", "Pod", "pods", json!({"spec":privileged})),
        (
            "apps/v1",
            "DaemonSet",
            "daemonsets",
            json!({"spec":{"selector":selector,"template":template(&privileged)}}),
        ),
        (
            "apps/v1",
            "StatefulSet",
            "statefulsets",
            json!({"spec":{"selector":selector,"template":template(&privileged)}}),
        ),
        ("batch/v1", "Job", "jobs", json!({"spec":job})),
        (
            "batch/v1",
            "CronJob",
            "cronjobs",
            json!({"spec":{"schedule":"@daily","jobTemplate":{"spec":job}}}),
        ),
    ] {
        let plan = compile(&[resource(api_version, kind, plural, "agent", &body)])?;
        assert!(
            has_risk(&plan, &format!("privileged-workload:{kind}/workload/agent")),
            "{kind}: {:?}",
            plan.indirect_risks
        );
        assert!(has_risk(&plan, "workload-service-account-authority"));
        assert!(!has_risk(&plan, "opaque-custom-resource-effects"));
        assert_eq!(derive_surface(&plan).images.len(), 1, "{kind}");
    }
    Ok(())
}

#[test]
fn host_access_and_secret_use_are_reported_and_a_confined_pod_is_not() -> TestResult {
    let daemon = |pod: Value| {
        compile(&[resource(
            "apps/v1",
            "DaemonSet",
            "daemonsets",
            "agent",
            &json!({"spec":{"selector":{"matchLabels":{"app":"agent"}},"template":template(&pod)}}),
        )])
    };
    let confined = pod(&json!({"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}}));
    let plan = daemon(confined.clone())?;
    assert!(
        !plan
            .indirect_risks
            .iter()
            .any(|risk| risk.starts_with("host-access") || risk.starts_with("privileged"))
    );
    let host = "host-access:DaemonSet/workload/agent";
    let privileged = "privileged-workload:DaemonSet/workload/agent";
    for (field, value, risk) in [
        ("/hostNetwork", json!(true), host),
        ("/hostPID", json!(true), host),
        (
            "/volumes",
            json!([{"name":"root","hostPath":{"path":"/"}}]),
            host,
        ),
        (
            "/containers/0/ports",
            json!([{"containerPort":80,"hostPort":80}]),
            host,
        ),
        (
            "/containers/0/securityContext",
            json!({"capabilities":{"add":["NET_ADMIN"]}}),
            privileged,
        ),
        (
            "/securityContext",
            json!({"seccompProfile":{"type":"Unconfined"}}),
            privileged,
        ),
        (
            "/volumes",
            json!([{"name":"keys","projected":{"sources":[{"secret":{"name":"keys"}}]}}]),
            "workload-secret-reference",
        ),
    ] {
        let mut changed = confined.clone();
        let (parent, key) = field.rsplit_once('/').ok_or("path")?;
        changed.pointer_mut(parent).ok_or("parent")?[key] = value;
        let plan = daemon(changed)?;
        assert!(has_risk(&plan, risk), "{field}: {:?}", plan.indirect_risks);
    }
    Ok(())
}

#[test]
fn a_managed_role_gives_the_controller_its_rules_and_no_way_past_them() -> TestResult {
    let role = resource(
        RBAC,
        "ClusterRole",
        "clusterroles",
        "academy-observer",
        &json!({"clusterScoped":true,"rules":observer_rules()}),
    );
    let binding = resource(
        RBAC,
        "ClusterRoleBinding",
        "clusterrolebindings",
        "academy-observer",
        &json!({"clusterScoped":true,
            "roleRef":{"apiGroup":"rbac.authorization.k8s.io","kind":"ClusterRole","name":"academy-observer"},
            "subjects":[{"apiGroup":"rbac.authorization.k8s.io","kind":"Group","name":"academy:observer"}]}),
    );
    let plan = compile(&[role, binding])?;
    for verb in ["list", "patch", "create"] {
        assert!(grants(&plan, verb, "clusterroles", &["academy-observer"]));
        assert!(grants(
            &plan,
            verb,
            "clusterrolebindings",
            &["academy-observer"]
        ));
    }
    let held = plan
        .capabilities
        .iter()
        .find(|c| c.resource == "pods" && c.verb == "get")
        .ok_or("the role's rules are not held")?;
    assert_eq!(held.namespace, "");
    assert_eq!(held.subresource.as_deref(), Some("log"));
    assert!(held.names.is_empty());
    assert!(
        plan.capabilities
            .iter()
            .all(|c| c.verb != "escalate" && c.verb != "bind")
    );
    assert!(has_risk(
        &plan,
        "role-administration:ClusterRole/academy-observer"
    ));
    // The rules are held, never used, so they are not an API the cluster must serve.
    assert!(
        plan.exercised_capabilities()
            .iter()
            .all(|c| c.resource != "pods")
    );
    Ok(())
}

#[test]
fn binding_a_role_from_elsewhere_reports_an_unchecked_grant() -> TestResult {
    let plan = compile(&[resource(
        RBAC,
        "ClusterRoleBinding",
        "clusterrolebindings",
        "academy-admin",
        &json!({"clusterScoped":true,
            "roleRef":{"apiGroup":"rbac.authorization.k8s.io","kind":"ClusterRole","name":"cluster-admin"},
            "subjects":[]}),
    )])?;
    assert!(grants(&plan, "bind", "clusterroles", &["cluster-admin"]));
    assert!(has_risk(
        &plan,
        "role-escalation:ClusterRoleBinding/academy-admin"
    ));

    let local = compile(&[
        resource(
            RBAC,
            "Role",
            "roles",
            "leader",
            &json!({"rules":[{"apiGroups":["coordination.k8s.io"],"resources":["leases"],
                "resourceNames":["b","a"],"verbs":["update"]}]}),
        ),
        resource(
            RBAC,
            "RoleBinding",
            "rolebindings",
            "leader",
            &json!({"roleRef":{"apiGroup":"rbac.authorization.k8s.io","kind":"Role","name":"leader"}}),
        ),
    ])?;
    let lease = local
        .capabilities
        .iter()
        .find(|c| c.resource == "leases")
        .ok_or("the local role's rules are not held")?;
    assert_eq!(lease.namespace, "workload");
    assert_eq!(lease.names, ["a", "b"]);
    assert!(!has_risk(
        &local,
        "role-escalation:RoleBinding/workload/leader"
    ));
    Ok(())
}

#[test]
fn rules_that_cannot_be_held_need_an_accepted_escalation() -> TestResult {
    for body in [
        json!({"clusterScoped":true,"rules":[{"nonResourceURLs":["/metrics"],"verbs":["get"]}]}),
        json!({"clusterScoped":true,"aggregationRule":{"clusterRoleSelectors":[{"matchLabels":{"a":"b"}}]}}),
    ] {
        let plan = compile(&[resource(
            RBAC,
            "ClusterRole",
            "clusterroles",
            "metrics",
            &body,
        )])?;
        assert!(grants(&plan, "escalate", "clusterroles", &["metrics"]));
        assert!(has_risk(&plan, "role-escalation:ClusterRole/metrics"));
    }
    Ok(())
}

#[test]
fn powerful_cluster_objects_each_name_their_own_risk() -> TestResult {
    let plan = compile(&[
        resource(
            "apiextensions.k8s.io/v1",
            "CustomResourceDefinition",
            "customresourcedefinitions",
            "widgets.example.com",
            &json!({"clusterScoped":true,"spec":{"group":"example.com"}}),
        ),
        resource(
            "admissionregistration.k8s.io/v1",
            "ValidatingWebhookConfiguration",
            "validatingwebhookconfigurations",
            "secretstore-validate",
            &json!({"clusterScoped":true,"webhooks":[]}),
        ),
        resource(
            "v1",
            "Namespace",
            "namespaces",
            "elsewhere",
            &json!({"clusterScoped":true}),
        ),
        resource("v1", "Secret", "secrets", "webhook-certificate", &json!({})),
        resource(
            "gateway.networking.k8s.io/v1",
            "GatewayClass",
            "gatewayclasses",
            "cilium",
            &json!({"clusterScoped":true,"spec":{"controllerName":"io.cilium/gateway-controller"}}),
        ),
    ])?;
    for risk in [
        "api-extension:CustomResourceDefinition/widgets.example.com",
        "admission-control:ValidatingWebhookConfiguration/secretstore-validate",
        "namespace-administration:Namespace/elsewhere",
        "managed-secret:Secret/workload/webhook-certificate",
        "opaque-custom-resource-effects",
    ] {
        assert!(has_risk(&plan, risk), "{risk}: {:?}", plan.indirect_risks);
    }
    assert!(plan.capabilities.iter().all(|c| !c.names.is_empty()));
    Ok(())
}

#[test]
fn identity_and_secret_values_still_cannot_cross_the_boundary() {
    let refused = |mut value: Value, change: fn(&mut Value)| {
        change(&mut value);
        compile(&[value]).is_err()
    };
    let secret = || resource("v1", "Secret", "secrets", "keys", &json!({}));
    let role = || {
        resource(
            RBAC,
            "ClusterRole",
            "clusterroles",
            "observer",
            &json!({"clusterScoped":true,"rules":observer_rules()}),
        )
    };
    assert!(refused(secret(), |v| v["desired"]["data"] = json!({"a":"Yg=="})));
    assert!(refused(secret(), |v| v["desired"]["stringData"] = json!({"a":"b"})));
    // A mapping cannot show one type's authority under another type's name.
    assert!(refused(secret(), |v| {
        v["kind"] = json!("Settings");
        v["desired"]["kind"] = json!("Settings");
    }));
    assert!(refused(secret(), |v| v["apiResource"]["plural"] = json!("settings")));
    assert!(refused(role(), |v| v["apiResource"]["scope"] = json!("Namespaced")));
    assert!(refused(role(), |v| v["namespace"] = json!("workload")));
    assert!(refused(role(), |v| v["desired"]["metadata"]["namespace"] =
        json!("workload")));
    assert!(refused(role(), |v| v["desired"]["status"] = json!({})));
    assert!(refused(role(), |v| v["desired"]["rulez"] = json!([])));
}

#[test]
fn the_generated_roles_hold_every_capability_and_no_other() -> TestResult {
    let plan = compile(&[
        resource(
            "batch/v1",
            "Job",
            "jobs",
            "settings",
            &json!({"spec":{"template":template(&pod(&json!({})))}}),
        ),
        resource(
            RBAC,
            "ClusterRole",
            "clusterroles",
            "observer",
            &json!({"clusterScoped":true,"rules":observer_rules()}),
        ),
    ])?;
    let documents = review_documents(&plan);
    let roles = documents["rbac.json"]["items"]
        .as_array()
        .ok_or("no roles")?;
    let scopes: Vec<_> = roles
        .iter()
        .map(|role| {
            (
                role["kind"].as_str(),
                role["metadata"]["namespace"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        scopes,
        [
            (Some("ClusterRole"), None),
            (Some("Role"), Some("apsides-system")),
            (Some("Role"), Some("workload")),
        ]
    );
    let granted: usize = roles
        .iter()
        .flat_map(|role| role["rules"].as_array().into_iter().flatten())
        .filter_map(|rule| rule["verbs"].as_array().map(Vec::len))
        .sum();
    assert_eq!(granted, plan.capabilities.len());
    assert!(
        roles[0]["rules"]
            .as_array()
            .ok_or("no rules")?
            .iter()
            .any(|rule| rule["resources"] == json!(["pods/log"])
                && rule["verbs"] == json!(["get", "list"])
                && rule.get("resourceNames").is_none())
    );
    Ok(())
}
