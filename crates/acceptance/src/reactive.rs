//! Verify the twelve shop decisions and the configuration each replica serves.
//!
//! All request paths, container identities and expected values come from this
//! acceptance example. Never persist application responses or input data.
use crate::{
    Error, Result, digest, ensure,
    objects::{Objects, controlled_by, deleting, pod_ready, text},
    wait, workload,
};
use compiler_core::{
    CompiledPlan, HANDLER_INPUT_REVISION_ANNOTATION, InputSnapshot, REVISION_ANNOTATION,
    RolloutOutcome, evaluate_rollout, handler_input_revision,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};

#[cfg(test)]
mod tests;

pub const DOMAIN: &str = "shop-reactive";
pub const NAMESPACE: &str = "shop-staging";
const SELECTOR: &str = "app=shop-reactive";
const INPUT: &str = "config-input";
const OUTPUT: &str = "config-result";
const FIXTURES: &str = include_str!("../../../examples/reactive/fixtures.json");

/// Change spelling, change the effective value, then reassert it after restart.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    Initial,
    Equivalent,
    Changed,
    Reaffirmed,
}

fn cases(edit: Edit) -> Result<BTreeMap<String, Value>> {
    let mut cases: BTreeMap<String, Value> = serde_json::from_str(FIXTURES)?;
    let config = cases
        .get_mut("config")
        .ok_or_else(|| Error::Input("missing config fixture".into()))?;
    let spelling = match edit {
        Edit::Initial => return Ok(cases),
        Edit::Equivalent => "TRUE",
        Edit::Changed => "off",
        Edit::Reaffirmed => "FALSE",
    };
    config["input"]["checkout"] = json!(spelling);
    config["input"]["recommendations"] = json!("false");
    if matches!(edit, Edit::Changed | Edit::Reaffirmed) {
        config["result"]["FEATURE_CHECKOUT"] = json!("false");
    }
    Ok(cases)
}

/// Publish only to the isolated shop namespace before activating the example.
///
/// # Errors
/// Refuses any pre-existing input or a different handler set.
pub async fn seed(objects: &Objects, plan: &CompiledPlan) -> Result {
    let fixtures = cases(Edit::Initial)?;
    ensure(
        plan.ir.domain.id == DOMAIN
            && plan.ir.domain.namespace == NAMESPACE
            && plan.ir.handlers.len() == 12
            && fixtures.len() == 12
            && plan
                .ir
                .handlers
                .iter()
                .all(|h| fixtures.contains_key(&h.id)),
        "unexpected shop program",
    )?;
    for (id, fixture) in fixtures {
        objects
            .create(&json!({
                "apiVersion":"v1", "kind":"ConfigMap", "metadata":{
                    "namespace":NAMESPACE, "name":format!("{id}-input")
                }, "data":fixture["input"]
            }))
            .await?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Version {
    uid: String,
    resource_version: String,
}

fn field(obj: &Value, path: &str) -> Result<String> {
    let value = text(obj, path);
    ensure(!value.is_empty(), "missing shop evidence field")?;
    Ok(value.to_owned())
}

fn version(obj: &Value) -> Result<Version> {
    ensure(!deleting(obj), "terminating shop object")?;
    Ok(Version {
        uid: field(obj, "/metadata/uid")?,
        resource_version: field(obj, "/metadata/resourceVersion")?,
    })
}

/// Object versions around a successful observation. No response body is recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    inputs: BTreeMap<String, Version>,
    outputs: BTreeMap<String, Version>,
    deployment_uid: String,
    generation: u64,
    revision: String,
    sets: BTreeMap<String, String>,
    current_set: String,
    pods: BTreeMap<String, Replica>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Replica {
    name: String,
    container: String,
    image_id: String,
    digest: String,
}

fn check_decisions(
    plan: &CompiledPlan,
    maps: &[Value],
    fixtures: &BTreeMap<String, Value>,
) -> Result<(BTreeMap<String, Version>, BTreeMap<String, Version>)> {
    let get = |name: &str| {
        maps.iter()
            .find(|m| m["metadata"]["name"] == name)
            .ok_or_else(|| Error::Check("missing shop input or output".into()))
    };
    let mut inputs = BTreeMap::new();
    let mut outputs = BTreeMap::new();
    for h in &plan.ir.handlers {
        let case = fixtures
            .get(&h.id)
            .ok_or_else(|| Error::Check("unexpected handler".into()))?;
        let input = format!("{}-input", h.id);
        let output = format!("{}-result", h.id);
        let source = get(&input)?;
        let result = get(&output)?;
        let revision =
            handler_input_revision(h, &BTreeMap::from([(input.clone(), case["input"].clone())]))?;
        ensure(
            source["data"] == case["input"]
                && result["data"] == case["result"]
                && result["metadata"]["annotations"][HANDLER_INPUT_REVISION_ANNOTATION] == revision,
            format!("{} decision or checkpoint has not settled", h.id),
        )?;
        inputs.insert(input, version(source)?);
        outputs.insert(output, version(result)?);
    }
    ensure(
        inputs.len() == 12 && outputs.len() == 12,
        "expected twelve decisions",
    )?;
    Ok((inputs, outputs))
}

fn expected_revision(plan: &CompiledPlan, data: Value) -> Result<String> {
    let snapshots = BTreeMap::from([(
        OUTPUT.into(),
        InputSnapshot::Available {
            data,
            authoritative_applied: true,
            version: None,
        },
    )]);
    match evaluate_rollout(plan, "deployment-shop-reactive", &snapshots, None)? {
        RolloutOutcome::Ready { revision } => Ok(revision),
        RolloutOutcome::Blocked { .. } => Err(Error::Check("shop rollout blocked".into())),
    }
}

fn expected_body(uid: &str, edit: Edit) -> String {
    let checkout = matches!(edit, Edit::Initial | Edit::Equivalent);
    format!("{uid}\n1\n{checkout}\nfalse\n")
}

// The API defaults the downward API version. No admission changes to the
// command or the four startup values are expected in this isolated cluster.
fn serves_reviewed_flags(pod: &Value, template: &Value) -> bool {
    let spec = &pod["spec"];
    let actual = &spec["containers"][0];
    let wanted = &template["containers"][0];
    let mut env = wanted["env"].clone();
    let Some(vars) = env.as_array_mut().filter(|vars| vars.len() == 4) else {
        return false;
    };
    for var in vars {
        if var["name"] == "POD_UID" && var["valueFrom"]["fieldRef"]["fieldPath"] == "metadata.uid" {
            var["valueFrom"]["fieldRef"]["apiVersion"] = json!("v1");
        }
    }
    spec["containers"]
        .as_array()
        .is_some_and(|cs| cs.len() == 1)
        && ["initContainers", "ephemeralContainers", "hostAliases"]
            .iter()
            .all(|key| spec[*key].is_null())
        && ["hostNetwork", "hostPID", "hostIPC", "shareProcessNamespace"]
            .iter()
            .all(|key| spec[*key].is_null() || spec[*key] == false)
        && spec["automountServiceAccountToken"] == false
        && spec["securityContext"] == template["securityContext"]
        && spec["volumes"] == template["volumes"]
        && actual["name"] == "storefront"
        && actual["command"].is_array()
        && actual["image"].is_string()
        && [
            "image",
            "command",
            "args",
            "securityContext",
            "volumeMounts",
            "resources",
            "lifecycle",
            "startupProbe",
            "livenessProbe",
            "workingDir",
        ]
        .iter()
        .all(|key| actual[*key] == wanted[*key])
        && actual["envFrom"].is_null()
        && actual["env"] == env
        && actual["readinessProbe"]
            == json!({
                "httpGet":{"path":"/flags","port":8080,"scheme":"HTTP"},
                "periodSeconds":3,"failureThreshold":3,"successThreshold":1,"timeoutSeconds":1
            })
}

fn replica(
    pod: &Value,
    owner: &str,
    revision: &str,
    wanted: &Value,
    edit: Edit,
) -> Result<(String, Replica)> {
    let uid = version(pod)?.uid;
    let status = &pod["status"]["containerStatuses"];
    let container = &status[0];
    ensure(
        pod_ready(pod)
            && controlled_by(pod, "ReplicaSet", owner)
            && pod["metadata"]["annotations"][REVISION_ANNOTATION] == revision
            && serves_reviewed_flags(pod, wanted)
            && status.as_array().is_some_and(|a| a.len() == 1)
            && container["name"] == "storefront"
            && container["ready"] == true
            && container["restartCount"] == 0,
        "unexpected or unavailable shop replica",
    )?;
    let sample = Replica {
        name: field(pod, "/metadata/name")?,
        container: field(container, "/containerID")?,
        image_id: field(container, "/imageID")?,
        digest: digest(expected_body(&uid, edit).as_bytes()),
    };
    Ok((uid, sample))
}

async fn snapshot(objects: &Objects, plan: &CompiledPlan, edit: Edit) -> Result<Snapshot> {
    let fixtures = cases(edit)?;
    let maps = objects
        .list("v1", "ConfigMap", Some(NAMESPACE), None)
        .await?;
    let (inputs, outputs) = check_decisions(plan, &maps, &fixtures)?;
    let revision = expected_revision(plan, fixtures["config"]["result"].clone())?;
    let deploy = objects
        .require("apps/v1", "Deployment", Some(NAMESPACE), DOMAIN)
        .await?;
    let deployment_uid = version(&deploy)?.uid;
    let generation = deploy["metadata"]["generation"]
        .as_u64()
        .ok_or_else(|| Error::Check("missing generation".into()))?;
    let status = &deploy["status"];
    ensure(
        deploy["spec"]["template"]["metadata"]["annotations"][REVISION_ANNOTATION] == revision
            && deploy["spec"]["replicas"] == 2
            && status["observedGeneration"] == generation
            && [
                "replicas",
                "updatedReplicas",
                "readyReplicas",
                "availableReplicas",
            ]
            .iter()
            .all(|key| status[*key] == 2),
        "shop rollout incomplete",
    )?;
    let desired = plan
        .ir
        .resources
        .iter()
        .find(|r| r.kind == "Deployment" && r.name == DOMAIN)
        .ok_or_else(|| Error::Check("missing reviewed shop Deployment".into()))?;
    let wanted = &desired.desired["spec"]["template"]["spec"];
    let mut sets = BTreeMap::new();
    let mut active = None;
    for rs in objects
        .list("apps/v1", "ReplicaSet", Some(NAMESPACE), Some(SELECTOR))
        .await?
    {
        let uid = version(&rs)?.uid;
        let rev = rs["spec"]["template"]["metadata"]["annotations"][REVISION_ANNOTATION]
            .as_str()
            .ok_or_else(|| Error::Check("missing ReplicaSet revision".into()))?;
        ensure(
            controlled_by(&rs, "Deployment", &deployment_uid),
            "foreign shop ReplicaSet",
        )?;
        if rev == revision {
            ensure(
                rs["spec"]["replicas"] == 2 && active.replace(uid.clone()).is_none(),
                "ambiguous active ReplicaSet",
            )?;
        } else {
            ensure(
                rs["spec"]["replicas"] == 0,
                "previous ReplicaSet is still active",
            )?;
        }
        sets.insert(uid, rev.to_owned());
    }
    let current_set = active.ok_or_else(|| Error::Check("no active ReplicaSet".into()))?;
    ensure(
        generation > 0 && (edit != Edit::Initial || sets.len() == 1),
        "unexpected shop rollout history",
    )?;
    let mut pods = BTreeMap::new();
    for pod in objects
        .list("v1", "Pod", Some(NAMESPACE), Some(SELECTOR))
        .await?
    {
        let (id, replica) = replica(&pod, &current_set, &revision, wanted, edit)?;
        ensure(pods.insert(id, replica).is_none(), "reused Pod identity")?;
    }
    ensure(pods.len() == 2, "expected two live shop Pods")?;
    Ok(Snapshot {
        inputs,
        outputs,
        deployment_uid,
        generation,
        revision,
        sets,
        current_set,
        pods,
    })
}

fn served(uid: &str, pod: &Replica, body: &[u8], edit: Edit) -> Result {
    ensure(
        body == expected_body(uid, edit).as_bytes() && digest(body) == pod.digest,
        "shop replica served the wrong startup flags or UID",
    )
}

async fn verify_serving(
    objects: &Objects,
    plan: &CompiledPlan,
    edit: Edit,
    expected: &Snapshot,
) -> Result {
    for (uid, pod) in &expected.pods {
        let body = workload::flags(objects, NAMESPACE, &pod.name).await?;
        served(uid, pod, &body, edit)?;
    }
    ensure(
        snapshot(objects, plan, edit).await? == *expected,
        "shop membership, decision or rollout changed during observation",
    )
}

/// Wait for all twelve checkpoints and a complete rollout. Once the cluster
/// declares success, a bad response is a failure, even if another Pod is good.
///
/// # Errors
/// Fails on timeout, incomplete checkpoints or any stale replica.
pub async fn observe(objects: &Objects, plan: &CompiledPlan, edit: Edit) -> Result<Snapshot> {
    let current = wait::until(
        "all shop decisions and both replicas",
        Duration::from_secs(360),
        async || Ok(Some(snapshot(objects, plan, edit).await?)),
    )
    .await?;
    verify_serving(objects, plan, edit, &current).await?;
    Ok(current)
}

fn config_input(snapshot: &Snapshot) -> Result<&Version> {
    snapshot
        .inputs
        .get(INPUT)
        .ok_or_else(|| Error::Check("missing shop configuration input".into()))
}

fn expected_change(before: &Snapshot, after: &Snapshot, edit: Edit) -> Result {
    let mut prior = before.clone();
    for (old, new, name) in [
        (&mut prior.inputs, &after.inputs, INPUT),
        (&mut prior.outputs, &after.outputs, OUTPUT),
    ] {
        let (Some(previous), Some(current)) = (old.get_mut(name), new.get(name)) else {
            return Err(Error::Check("missing shop configuration evidence".into()));
        };
        ensure(
            previous.uid == current.uid && previous.resource_version != current.resource_version,
            "configuration input and decision must advance in place",
        )?;
        previous.clone_from(current);
    }
    if matches!(edit, Edit::Equivalent | Edit::Reaffirmed) {
        return ensure(
            prior == *after,
            "equivalent edit changed a replica, rollout or unrelated decision",
        );
    }
    ensure(
        edit == Edit::Changed
            && prior.inputs == after.inputs
            && prior.outputs == after.outputs
            && before.deployment_uid == after.deployment_uid
            && before.generation.checked_add(1) == Some(after.generation)
            && before.revision != after.revision
            && !before.sets.contains_key(&after.current_set)
            && after.sets.len() == before.sets.len() + 1
            && before
                .sets
                .iter()
                .all(|(id, rev)| after.sets.get(id) == Some(rev))
            && before.pods.len() == 2
            && after.pods.len() == 2
            && before.pods.keys().all(|id| !after.pods.contains_key(id)),
        "effective edit did not replace both Pods in exactly one rollout",
    )
}

/// Apply one reviewed edit to the original input, with UID and version preconditions.
///
/// # Errors
/// Rejects concurrent edits and any other change in the domain.
pub async fn publish(
    objects: &Objects,
    plan: &CompiledPlan,
    before: &Snapshot,
    edit: Edit,
) -> Result<Snapshot> {
    ensure(edit != Edit::Initial, "initial input was already published")?;
    let mut source = objects
        .require("v1", "ConfigMap", Some(NAMESPACE), INPUT)
        .await?;
    ensure(
        &version(&source)? == config_input(before)?,
        "configuration source changed before edit",
    )?;
    source["data"] = cases(edit)?["config"]["input"].clone();
    let published = objects.replace(&source).await?;
    let after = observe(objects, plan, edit).await?;
    ensure(
        &version(&published)? == config_input(&after)?,
        "unexpected configuration edit",
    )?;
    expected_change(before, &after, edit)?;
    Ok(after)
}

/// Compare two fully observed states across a quiet period or a controller restart.
///
/// # Errors
/// A changed input, output, generation, replica, or flag response fails the check.
pub async fn unchanged(
    objects: &Objects,
    plan: &CompiledPlan,
    edit: Edit,
    before: &Snapshot,
) -> Result {
    tokio::time::sleep(Duration::from_secs(20)).await;
    ensure(
        snapshot(objects, plan, edit).await? == *before,
        "shop changed during the observation period",
    )?;
    verify_serving(objects, plan, edit, before).await
}
