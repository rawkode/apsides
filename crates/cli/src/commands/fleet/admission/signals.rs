//! Additional, protected enrollments for non-sensitive dynamic workloads.
//! The runtime can change declared data and derived revision annotations.
//! No controller or signal publisher may widen the approved workload shape.

use super::{ConfigMap, Result, Value, principal};
use compiler_core::{
    CompiledPlan, HANDLER_INPUT_REVISION_ANNOTATION as CHECKPOINT, HANDLER_OUTPUT_LABEL, InputMode,
    InputSnapshot, Ir, REVISION_ANNOTATION, Resource, RolloutOutcome, canonical_bytes,
    evaluate_rollout, handler_input_revision,
};
use kube::{Api, Client};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Publisher {
    uid: String,
    account: String,
    account_uid: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Enrollment {
    /// Input ID to its independently provisioned object and platform writer.
    publishers: BTreeMap<String, Publisher>,
    /// Output resource ID to the UID observed after metadata-only bootstrap.
    output_uids: BTreeMap<String, String>,
}

fn data_ok(ir: &Ir, data: &Value) -> Result<()> {
    if !data
        .as_object()
        .is_some_and(|map| map.values().all(Value::is_string))
        || canonical_bytes(data)?.len() > ir.domain.budgets.max_object_bytes
    {
        return Err("invalid or oversized signal data".into());
    }
    Ok(())
}

impl Enrollment {
    /// Authorize only a data update on the existing named signal. The caller
    /// still checks the profile, the anchored generation and the admitted UID.
    pub(super) fn publish(&self, request: &Value, ir: &Ir, id: &str) -> Result<()> {
        let pin = self.publishers.get(id).ok_or("unknown signal")?;
        let before = &request["oldObject"];
        let after = &request["object"];
        if request["operation"] != "UPDATE"
            || pin.uid.is_empty()
            || before["metadata"]["uid"] != pin.uid
            || !pin.account.starts_with("signal-")
            || pin.account_uid.is_empty()
            || after.get("binaryData").is_some()
        {
            return Err("signal publisher identity or operation changed".into());
        }
        principal(
            request,
            &ir.domain.control_namespace,
            &pin.account,
            &pin.account_uid,
        )?;
        data_ok(ir, &after["data"])?;
        let mut prior = before.clone();
        let mut proposed = after.clone();
        for obj in [&mut prior, &mut proposed] {
            obj.as_object_mut().ok_or("invalid signal")?.remove("data");
            obj["metadata"]
                .as_object_mut()
                .ok_or("missing metadata")?
                .remove("managedFields");
        }
        if prior != proposed {
            return Err("unexpected signal fields".into());
        }
        Ok(())
    }

    fn enrolled(&self, id: &str, mode: InputMode) -> Result<&str> {
        let uid = match mode {
            InputMode::Observed => self.publishers.get(id).map(|p| &p.uid),
            InputMode::Output => self.output_uids.get(id),
            InputMode::Managed => None,
        };
        Ok(uid
            .filter(|val| !val.is_empty())
            .ok_or("missing signal UID")?)
    }

    async fn read(&self, client: &Client, ir: &Ir, target: &str) -> Result<Snapshots> {
        let api: Api<ConfigMap> = Api::namespaced(client.clone(), &ir.domain.namespace);
        let mut values = BTreeMap::new();
        let mut snapshots = BTreeMap::new();
        for id in fleet::signals::dependencies(ir, target) {
            let input = ir
                .inputs
                .iter()
                .find(|i| i.id == id)
                .ok_or("unknown signal")?;
            let expected = self.enrolled(id, input.mode)?;
            let object = api.get(&input.name).await?;
            let meta = &object.metadata;
            if meta.uid.as_deref() != Some(expected)
                || meta.namespace.as_ref() != Some(&ir.domain.namespace)
                || meta.name.as_ref() != Some(&input.name)
                || meta.resource_version.as_deref().is_none_or(str::is_empty)
                || meta.deletion_timestamp.is_some()
                || object.binary_data.is_some()
            {
                return Err("signal UID, state or namespace changed".into());
            }
            let data = serde_json::to_value(object.data.clone().unwrap_or_default())?;
            data_ok(ir, &data)?;
            values.insert(id.to_owned(), data);
            snapshots.insert(id.to_owned(), object);
        }
        let values = Snapshots(values);
        for (id, obj) in &snapshots {
            if ir.outputs.iter().any(|o| o.id == *id) {
                let revision = values.revision(ir, id)?;
                let meta = &obj.metadata;
                if meta.annotations.as_ref().and_then(|m| m.get(CHECKPOINT)) != Some(&revision)
                    || meta
                        .labels
                        .as_ref()
                        .and_then(|m| m.get(HANDLER_OUTPUT_LABEL))
                        != Some(id)
                {
                    return Err("stale or unmarked handler output".into());
                }
            }
        }
        // No list/watch or cluster-wide access. Reject mixed reads across
        // source and output before making the independent profile check.
        for obj in snapshots.values() {
            if api
                .get(obj.metadata.name.as_ref().ok_or("missing signal name")?)
                .await?
                != *obj
            {
                return Err("signal changed during verification".into());
            }
        }
        Ok(values)
    }

    pub(super) async fn desired(
        &self,
        request: &Value,
        plan: &CompiledPlan,
        resource: &Resource,
        client: &Client,
        controller: bool,
    ) -> Result<Value> {
        let ir = &plan.ir;
        let mut desired = resource.desired.clone();
        if resource.handler_output {
            let pin = self.output_uids.get(&resource.id);
            if request["operation"] == "CREATE" {
                if pin.is_some() {
                    return Err("re-enroll the missing handler output".into());
                }
                // No revision, data or additional fields on bootstrap.
                return Ok(desired);
            }
            let uid = self.enrolled(&resource.id, InputMode::Output)?;
            let obj = &request["object"];
            if obj["metadata"]["uid"] != uid {
                return Err("handler output was replaced".into());
            }
            let old = &request["oldObject"];
            let revision = &obj["metadata"]["annotations"][CHECKPOINT];
            if obj["data"] != old["data"] || revision != &old["metadata"]["annotations"][CHECKPOINT]
            {
                let values = self.read(client, ir, &resource.id).await?;
                if *revision != values.revision(ir, &resource.id)? {
                    return Err("output lacks the current handler revision".into());
                }
            }
            if let Some(data) = obj.get("data") {
                data_ok(ir, data)?;
                desired["data"] = data.clone();
            }
            if !revision.is_null() {
                desired["metadata"]["annotations"][CHECKPOINT] = revision.clone();
            }
        } else if ir.reactions.iter().any(|r| r.target == resource.id) {
            let revision = if controller {
                // The controller may change only Deployment metadata. Its
                // previously admitted template stays byte-for-byte identical.
                request["oldObject"]["spec"]["template"]["metadata"]["annotations"]
                    [REVISION_ANNOTATION]
                    .clone()
            } else {
                let values = self.read(client, ir, &resource.id).await?;
                Value::String(values.rollout(plan, &resource.id)?)
            };
            desired["spec"]["template"]["metadata"]["annotations"][REVISION_ANNOTATION] = revision;
        }
        Ok(desired)
    }
}

struct Snapshots(BTreeMap<String, Value>);

impl Snapshots {
    fn revision(&self, ir: &Ir, output: &str) -> Result<String> {
        let handler = ir
            .handlers
            .iter()
            .find(|h| h.outputs.iter().any(|id| id == output))
            .ok_or("unbound handler output")?;
        let inputs = self
            .0
            .iter()
            .filter(|(id, _)| handler.inputs.contains(id))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        Ok(handler_input_revision(handler, &inputs)?)
    }

    fn rollout(self, plan: &CompiledPlan, target: &str) -> Result<String> {
        let snapshots = self
            .0
            .into_iter()
            .map(|(id, data)| {
                (
                    id,
                    InputSnapshot::Available {
                        data,
                        authoritative_applied: false,
                        version: None,
                    },
                )
            })
            .collect();
        if let RolloutOutcome::Ready { revision } =
            evaluate_rollout(plan, target, &snapshots, None)?
        {
            return Ok(revision);
        }
        Err("unavailable rollout revision".into())
    }
}
