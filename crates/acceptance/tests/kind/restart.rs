//! Restart the writer process. Its Envoy proxy is a separate Pod.
use crate::support::writer_checkpoint;
use acceptance::{
    Error, Result,
    bootstrap::Platform,
    ensure,
    objects::{Objects, controlled_by, deleting, pod_ready, text},
    pair::CONTROL_NAMESPACE,
    wait,
};
use platform::{RuntimeBinding, WriterCheckpoint};
use serde::Serialize;
use serde_json::Value;
use std::time::Duration;

#[derive(PartialEq, Eq, Serialize)]
struct Process {
    uid: String,
    container: String,
}

#[derive(Serialize)]
pub(super) struct Restart {
    previous: Process,
    current: Process,
    #[serde(rename = "deploymentUid")]
    deployment_uid: String,
    #[serde(rename = "replicaSetUid")]
    set_uid: String,
    #[serde(skip)]
    checkpoint: WriterCheckpoint,
}

fn ready(pod: &Value, binding: &RuntimeBinding) -> Result<Process> {
    let container = &pod["spec"]["containers"][0];
    let status = &pod["status"]["containerStatuses"][0];
    let uid = text(pod, "/metadata/uid");
    let id = text(status, "/containerID");
    ensure(
        !uid.is_empty()
            && !id.is_empty()
            && pod_ready(pod)
            && pod["metadata"]["labels"]["apsides.dev/generation"] == binding.generation_id
            && pod["spec"]["containers"]
                .as_array()
                .is_some_and(|cs| cs.len() == 1)
            && container["name"] == "controller"
            && container["image"] == binding.controller_image
            && status["name"] == "controller"
            && status["ready"] == true,
        "expected one ready controller in the active generation",
    )?;
    Ok(Process {
        uid: uid.to_owned(),
        container: id.to_owned(),
    })
}

// The termination-evidence finalizer retains the old Pod. A deletion
// timestamp alone is insufficient to establish that its process stopped.
fn stopped(pod: &Value, old: &Process) -> bool {
    let status = &pod["status"]["containerStatuses"][0];
    let exit = &status["state"]["terminated"];
    deleting(pod)
        && text(pod, "/metadata/uid") == old.uid
        && matches!(text(pod, "/status/phase"), "Succeeded" | "Failed")
        && status["name"] == "controller"
        && exit["containerID"] == old.container
        && exit["reason"] != "ContainerStatusUnknown"
        && !text(exit, "/finishedAt").is_empty()
}

fn writer_set(deployment: &Value, sets: &[Value], expected: &str) -> Result<String> {
    ensure(
        !expected.is_empty()
            && !deleting(deployment)
            && text(deployment, "/metadata/uid") == expected
            && deployment["spec"]["replicas"] == 1,
        "active writer Deployment changed",
    )?;
    let mut live = sets
        .iter()
        .filter(|set| controlled_by(set, "Deployment", expected) && set["spec"]["replicas"] == 1);
    let rs = live
        .next()
        .ok_or_else(|| Error::Check("no owned writer ReplicaSet".into()))?;
    let uid = text(rs, "/metadata/uid");
    ensure(
        !uid.is_empty() && !deleting(rs) && live.next().is_none(),
        "unexpected writer ReplicaSet",
    )?;
    Ok(uid.to_owned())
}

async fn writer(
    objects: &Objects,
    binding: &RuntimeBinding,
    deployment_uid: &str,
    old: Option<&Process>,
) -> Result<(Value, Process, String)> {
    let account = format!("{}-process", binding.service_account_name);
    let sets = objects
        .list("apps/v1", "ReplicaSet", Some(CONTROL_NAMESPACE), None)
        .await?;
    let deployment = objects
        .require(
            "apps/v1",
            "Deployment",
            Some(CONTROL_NAMESPACE),
            &binding.service_account_name,
        )
        .await?;
    let set = writer_set(&deployment, &sets, deployment_uid)?;
    let pods = objects
        .list("v1", "Pod", Some(CONTROL_NAMESPACE), None)
        .await?;
    let matches = pods
        .iter()
        .filter(|p| text(p, "/spec/serviceAccountName") == account);
    let mut retired = false;
    let mut active = None;
    for pod in matches {
        ensure(controlled_by(pod, "ReplicaSet", &set), "unowned writer Pod")?;
        if old.is_some_and(|previous| stopped(pod, previous)) {
            retired = true;
        } else {
            ensure(active.replace(pod).is_none(), "ambiguous writer Pod set")?;
        }
    }
    ensure(
        retired == old.is_some(),
        "missing evidence that the old writer stopped",
    )?;
    let listed = active.ok_or_else(|| Error::Check("missing controller".into()))?;
    // Fetch a full object (including kind and API version) for conditional deletion.
    let pod = objects
        .require(
            "v1",
            "Pod",
            Some(CONTROL_NAMESPACE),
            text(listed, "/metadata/name"),
        )
        .await?;
    let process = ready(&pod, binding)?;
    ensure(
        controlled_by(&pod, "ReplicaSet", &set)
            && text(&pod, "/spec/serviceAccountName") == account
            && process == ready(listed, binding)?,
        "controller changed during restart observation",
    )?;
    Ok((pod, process, set))
}

pub(super) async fn controller(
    objects: &Objects,
    platform: &Platform,
    domain: &str,
) -> Result<Restart> {
    let checkpoint = writer_checkpoint(&platform.registry().await?, domain)?.clone();
    let binding = &checkpoint.runtime_binding;
    ensure(
        binding.domain_id == domain && checkpoint.control_namespace == CONTROL_NAMESPACE,
        "unexpected writer scope",
    )?;
    let deployment_uid = checkpoint.controller_deployment_uid.clone();
    let (pod, previous, set_uid) = writer(objects, binding, &deployment_uid, None).await?;
    objects.delete(&pod).await?;
    let current = wait::until(
        "one replacement controller to become ready",
        Duration::from_secs(180),
        async || {
            let (_, process, rs) =
                writer(objects, binding, &deployment_uid, Some(&previous)).await?;
            ensure(rs == set_uid, "writer ReplicaSet changed")?;
            Ok(
                (process.uid != previous.uid && process.container != previous.container)
                    .then_some(process),
            )
        },
    )
    .await?;
    let evidence = Restart {
        previous,
        current,
        deployment_uid,
        set_uid,
        checkpoint,
    };
    evidence.verify(objects, platform).await?;
    Ok(evidence)
}

impl Restart {
    pub(super) async fn verify(&self, objects: &Objects, platform: &Platform) -> Result {
        let binding = &self.checkpoint.runtime_binding;
        let (_, process, set) =
            writer(objects, binding, &self.deployment_uid, Some(&self.previous)).await?;
        ensure(
            self.current == process
                && self.set_uid == set
                && writer_checkpoint(&platform.registry().await?, &binding.domain_id)?
                    == &self.checkpoint,
            "writer binding or process changed during observation",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn writer_requires_the_protected_deployment_and_an_owned_replica_set() -> Result {
        let deploy = json!({"metadata":{"uid":"original"},"spec":{"replicas":1}});
        let mut sets = [json!({"metadata":{"uid":"rs","ownerReferences":[{
            "kind":"Deployment","uid":"original","controller":true
        }]},"spec":{"replicas":1}})];
        let owner = writer_set(&deploy, &sets, "original")?;
        assert_eq!(owner, "rs");
        assert!(!controlled_by(
            &json!({"metadata":{"uid":"pod"}}),
            "ReplicaSet",
            &owner
        ));
        assert!(writer_set(&deploy, &sets, "different").is_err());
        sets[0]["metadata"]["ownerReferences"][0]["uid"] = json!("other");
        assert!(writer_set(&deploy, &sets, "original").is_err());
        sets[0]["metadata"]["ownerReferences"] = json!([]);
        assert!(writer_set(&deploy, &sets, "original").is_err());
        Ok(())
    }

    #[test]
    fn deleting_or_unknown_writers_are_not_evidence_of_a_restart() {
        let old = Process {
            uid: "old".into(),
            container: "old-id".into(),
        };
        let mut pod = json!({
            "metadata":{"uid":"old","deletionTimestamp":"2026-01-01T00:00:00Z"},
            "status":{"phase":"Running","containerStatuses":[{
                "name":"controller","state":{"terminated":{"containerID":"old-id",
                "reason":"Error","finishedAt":"2026-01-01T00:00:01Z"}}
            }]}
        });
        assert!(!stopped(&pod, &old));
        pod["status"]["phase"] = json!("Failed");
        assert!(stopped(&pod, &old));
        let exit = &mut pod["status"]["containerStatuses"][0]["state"]["terminated"];
        exit["containerID"] = json!("another");
        assert!(!stopped(&pod, &old));
        let exit = &mut pod["status"]["containerStatuses"][0]["state"]["terminated"];
        exit["containerID"] = json!("old-id");
        exit["reason"] = json!("ContainerStatusUnknown");
        assert!(!stopped(&pod, &old));
    }
}
