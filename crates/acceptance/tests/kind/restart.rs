//! Restart the writer process. Its Envoy proxy is a separate Pod.
use crate::support::writer_checkpoint;
use acceptance::{
    Error, Result,
    bootstrap::Platform,
    ensure,
    objects::{Objects, deleting, pod_ready, text},
    pair::CONTROL_NAMESPACE,
    wait,
};
use platform::RuntimeBinding;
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
    #[serde(skip)]
    binding: RuntimeBinding,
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

async fn writer(
    objects: &Objects,
    binding: &RuntimeBinding,
    old: Option<&Process>,
) -> Result<(Value, Process)> {
    let account = format!("{}-process", binding.service_account_name);
    let pods = objects
        .list("v1", "Pod", Some(CONTROL_NAMESPACE), None)
        .await?;
    let mut matches = pods
        .iter()
        .filter(|p| text(p, "/spec/serviceAccountName") == account);
    let mut retired = false;
    let mut active = None;
    for pod in &mut matches {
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
        text(&pod, "/spec/serviceAccountName") == account && process == ready(listed, binding)?,
        "controller changed during restart observation",
    )?;
    Ok((pod, process))
}

pub(super) async fn controller(
    objects: &Objects,
    platform: &Platform,
    domain: &str,
) -> Result<Restart> {
    let binding = writer_checkpoint(&platform.registry().await?, domain)?
        .runtime_binding
        .clone();
    let (pod, previous) = writer(objects, &binding, None).await?;
    objects.delete(&pod).await?;
    let current = wait::until(
        "one replacement controller to become ready",
        Duration::from_secs(180),
        async || {
            let (_, process) = writer(objects, &binding, Some(&previous)).await?;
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
        binding,
    };
    evidence.verify(objects, platform).await?;
    Ok(evidence)
}

impl Restart {
    pub(super) async fn verify(&self, objects: &Objects, platform: &Platform) -> Result {
        let (_, process) = writer(objects, &self.binding, Some(&self.previous)).await?;
        ensure(
            self.current == process
                && writer_checkpoint(&platform.registry().await?, &self.binding.domain_id)?
                    .runtime_binding
                    == self.binding,
            "writer binding or process changed during observation",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
