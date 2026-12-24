//! Putting a controller on the cluster and waiting until it has applied its
//! whole program.

use super::{
    controller::{BUILD_ANNOTATION, Controller},
    live::applied_by,
};
use crate::Result;
use compiler_core::CompiledPlan;
use k8s_openapi::api::{
    apps::v1::Deployment,
    core::v1::{ConfigMap, Namespace, Pod},
};
use kube::{
    Api, Client,
    api::{ApiResource, DynamicObject, ListParams, LogParams, Patch, PatchParams},
    core::{GroupVersionKind, TypeMeta},
};
use serde_json::Value;
use std::time::Duration;
use tokio::time::{Instant, sleep};

/// The field manager of the controller's own objects.
pub const FIELD_MANAGER: &str = "aps-deploy";
const POLL: Duration = Duration::from_secs(1);

/// Refuse a program that `aps fleet` runs. Its controller applies the same
/// objects under the same name, so the two would undo each other's work.
pub async fn require_unprotected(client: &Client, plan: &CompiledPlan) -> Result<()> {
    let domain = &plan.ir.domain;
    let records: Api<ConfigMap> = Api::namespaced(client.clone(), &domain.control_namespace);
    match records
        .get_opt(&format!("apsides-activation-{}", domain.id))
        .await
    {
        Ok(None) => Ok(()),
        // A job without access to the records was not set up for `aps fleet`.
        Err(kube::Error::Api(status)) if status.code == 403 => Ok(()),
        Ok(Some(_)) => Err(format!(
            "{} is deployed through aps fleet in namespace {}",
            domain.id, domain.control_namespace
        )
        .into()),
        Err(error) => Err(error.into()),
    }
}

/// The controller needs a role in every namespace it works in before it starts,
/// so it cannot create them itself.
pub async fn require_namespaces(client: &Client, controller: &Controller) -> Result<()> {
    let api: Api<Namespace> = Api::all(client.clone());
    let mut missing = Vec::new();
    for namespace in controller.namespaces() {
        match api.get_metadata_opt(namespace).await {
            Ok(Some(_)) => {}
            Ok(None) => missing.push(namespace.as_str()),
            // Applying into a namespace that is not there says so clearly.
            Err(kube::Error::Api(status)) if status.code == 403 => {}
            Err(error) => return Err(error.into()),
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("create these namespaces first: {}", missing.join(", ")).into())
    }
}

pub async fn install(client: &Client, controller: &Controller) -> Result<()> {
    for object in controller.access() {
        apply(client, object).await?;
    }
    apply(client, controller.deployment()).await?;
    // Another job that finished in the meantime removes the access of every
    // build but its own. From here on it sees this build and leaves it alone.
    for object in controller.access() {
        apply(client, object).await?;
    }
    Ok(())
}

async fn apply(client: &Client, object: &Value) -> Result<()> {
    let text = |pointer: &str| {
        object
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or("")
    };
    let (kind, name) = (text("/kind"), text("/metadata/name"));
    let gvk = GroupVersionKind::try_from(TypeMeta {
        api_version: text("/apiVersion").into(),
        kind: kind.into(),
    })?;
    let resource = ApiResource::from_gvk(&gvk);
    let api: Api<DynamicObject> = match text("/metadata/namespace") {
        "" => Api::all_with(client.clone(), &resource),
        namespace => Api::namespaced_with(client.clone(), namespace, &resource),
    };
    let failed = |error: kube::Error| format!("cannot apply {kind} {name}: {error}");
    let existing = api.get_metadata_opt(name).await.map_err(failed)?;
    if existing.is_some_and(|existing| !applied_by(&existing.metadata, FIELD_MANAGER)) {
        return Err(format!("{kind} {name} exists and was not created by aps deploy").into());
    }
    // These objects belong to this command alone, so a manual change to one of
    // them does not stop a deployment.
    let parameters = PatchParams::apply(FIELD_MANAGER).force();
    api.patch(name, &parameters, &Patch::Apply(object))
        .await
        .map_err(failed)?;
    Ok(())
}

/// Refuse to go on once another job has deployed another build.
pub async fn require_current(client: &Client, controller: &Controller) -> Result<Deployment> {
    let text = |pointer: &str| {
        let value = controller.deployment().pointer(pointer);
        value.and_then(Value::as_str).unwrap_or("")
    };
    let api: Api<Deployment> = Api::namespaced(client.clone(), text("/metadata/namespace"));
    let deployment = api.get(text("/metadata/name")).await?;
    let build = deployment
        .metadata
        .annotations
        .as_ref()
        .and_then(|annotations| annotations.get(BUILD_ANNOTATION));
    if build.map(String::as_str) == Some(controller.name()) {
        Ok(deployment)
    } else {
        Err("another deployment of this program replaced this one".into())
    }
}

/// Wait until the controller reports that it applied everything it declares.
pub async fn wait(client: &Client, controller: &Controller, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while !rolled_out(&require_current(client, controller).await?) {
        if Instant::now() >= deadline {
            let details = pod_details(client, controller)
                .await
                .unwrap_or_else(|error| format!("its pod could not be inspected: {error}"));
            return Err(format!(
                "the controller did not apply the whole program within {} seconds, so nothing \
                 was cleaned up\n{details}",
                timeout.as_secs()
            )
            .into());
        }
        sleep(POLL).await;
    }
    Ok(())
}

fn rolled_out(deployment: &Deployment) -> bool {
    let Some(status) = &deployment.status else {
        return false;
    };
    status.observed_generation >= deployment.metadata.generation
        && status.updated_replicas == Some(1)
        && status.replicas == Some(1)
        && status.available_replicas == Some(1)
}

/// Why the pod is waiting, or the last thing it said.
async fn pod_details(client: &Client, controller: &Controller) -> Result<String> {
    let namespace = &controller.namespaces()[0];
    let pods: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let selector = controller.deployment()["spec"]["selector"]["matchLabels"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| Some(format!("{key}={}", value.as_str()?)))
        .collect::<Vec<_>>()
        .join(",");
    let listed = pods.list(&ListParams::default().labels(&selector)).await?;
    let Some(pod) = listed.items.into_iter().max_by(|left, right| {
        let created = |pod: &Pod| pod.metadata.creation_timestamp.as_ref().map(|time| time.0);
        created(left).cmp(&created(right))
    }) else {
        return Ok("no pod was created for it".into());
    };
    let name = pod.metadata.name.unwrap_or_default();
    let waiting = pod
        .status
        .and_then(|status| status.container_statuses)
        .into_iter()
        .flatten()
        .find_map(|container| container.state?.waiting);
    if let Some(waiting) = waiting {
        return Ok(format!(
            "pod {namespace}/{name}: {} {}",
            waiting.reason.unwrap_or_default(),
            waiting.message.unwrap_or_default()
        ));
    }
    let parameters = LogParams {
        tail_lines: Some(5),
        ..LogParams::default()
    };
    let logs = pods.logs(&name, &parameters).await?;
    Ok(format!("pod {namespace}/{name}:\n{}", logs.trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_rollout_is_done_when_only_the_new_pod_is_ready() -> Result<()> {
        for (generation, updated, replicas, available, done) in [
            (2, 1, 1, 1, true),
            (1, 1, 1, 1, false),
            (2, 0, 1, 1, false),
            (2, 1, 2, 1, false),
            (2, 1, 1, 0, false),
        ] {
            let deployment = serde_json::from_value(json!({
                "metadata": {"generation": 2},
                "status": {"observedGeneration": generation, "updatedReplicas": updated,
                    "replicas": replicas, "availableReplicas": available},
            }))?;
            assert_eq!(rolled_out(&deployment), done);
        }
        Ok(())
    }
}
