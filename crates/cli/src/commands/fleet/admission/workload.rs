use super::{Result, Value, Writer, document, principal};
use compiler_core::{Ir, derive_surface, digest};
use fleet::{
    catalog::{Binding, Resolution},
    fence::Policy,
};

impl Writer {
    pub(super) fn check(
        &self,
        request: &Value,
        policy: &Policy,
        ns: &str,
        kind: &str,
        name: &str,
    ) -> Result<Binding> {
        let subject = &self.subject;
        let release = &subject.release;
        let identity = deploy::allocation_names(&release.registry_uid, release.sequence)?;
        principal(
            request,
            &policy.cluster.control_namespace,
            &identity.service_account_name,
            &self.service_account_uid,
        )?;
        let resolution: Resolution = document(&self.resolution, "protected resolution")?;
        let entry = resolution.checked_target(&subject.target)?;
        let binding = &entry.input.profile;
        let ir: Ir = document(&self.ir, "protected IR")?;
        let plan = compiler_core::validate(&ir)?;
        entry.check(&plan)?;
        if release.generation != identity.generation_id
            || release.transition != identity.transition_id
            || release.ir_digest != plan.ir_digest
            || release.surface_digest != digest(&derive_surface(&plan))?
            || subject.input_digest != entry.input_digest
            || subject.candidate_digest != entry.candidate_digest
            || binding.namespace != ns
            || policy.cluster_binding != binding.cluster_binding
            || policy.cluster.control_namespace != ir.domain.control_namespace
        {
            return Err("release or target changed".into());
        }
        let resource = ir
            .resources
            .iter()
            .find(|r| r.kind == kind && r.name == name && r.namespace == ns)
            .ok_or("resource is outside reviewed scope")?;
        check_object(&resource.desired, &request["object"])?;
        Ok(binding.clone())
    }
}

// Admission objects include server defaults, allocation fields and controller
// metadata. Match every requested value and the entire membership of arrays.
// Platform policy and the runtime ownership check still govern extra fields.
fn contains(actual: &Value, expected: &Value) -> bool {
    match expected {
        Value::Object(fields) => {
            actual.is_object()
                && fields
                    .iter()
                    .all(|(k, v)| actual.get(k).is_some_and(|a| contains(a, v)))
        }
        Value::Array(items) => actual.as_array().is_some_and(|a| {
            a.len() == items.len() && a.iter().zip(items).all(|(x, y)| contains(x, y))
        }),
        _ => actual == expected,
    }
}

fn check_object(expected: &Value, actual: &Value) -> Result<()> {
    if !contains(actual, expected) {
        return Err("unapproved workload change".into());
    }
    let spec = &actual["spec"];
    let ok = match actual["kind"].as_str() {
        Some("ConfigMap") => actual["data"] == expected["data"] && actual["binaryData"].is_null(),
        Some("Service") => {
            spec["selector"] == expected["spec"]["selector"]
                && spec["type"] == "ClusterIP"
                && spec["externalIPs"].is_null()
                && spec["externalName"].is_null()
        }
        Some("Deployment") => {
            let pod = &spec["template"]["spec"];
            let container = &pod["containers"][0];
            spec["selector"] == expected["spec"]["selector"]
                && pod["volumes"].is_null()
                && pod["initContainers"].is_null()
                && pod["ephemeralContainers"].is_null()
                && ["hostPID", "hostIPC", "hostNetwork"]
                    .iter()
                    .all(|k| pod[k] != true)
                && container["envFrom"].is_null()
                && container["volumeMounts"].is_null()
                && container["command"].is_null()
                && container["args"].is_null()
                && container["lifecycle"].is_null()
                && container["securityContext"]["privileged"] != true
                && container["securityContext"]["capabilities"]["add"].is_null()
        }
        _ => false,
    };
    if !ok {
        return Err("unexpected workload settings".into());
    }
    Ok(())
}
