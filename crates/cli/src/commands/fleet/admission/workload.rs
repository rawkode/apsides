use super::{Result, Value, Writer, document, principal};
use compiler_core::{Ir, derive_surface, digest};
use fleet::{
    catalog::{Binding, Resolution},
    fence::Policy,
};

impl Writer {
    pub(super) async fn check(
        &self,
        request: &Value,
        policy: &Policy,
        ns: &str,
        kind: &str,
        name: &str,
        client: &kube::Client,
    ) -> Result<Binding> {
        let subject = &self.subject;
        let release = &subject.release;
        let identity = deploy::allocation_names(&release.registry_uid, release.sequence)?;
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
        if kind == "ConfigMap"
            && let Some(input) = ir.inputs.iter().find(|i| {
                i.mode == compiler_core::InputMode::Observed
                    && i.kind == "ConfigMap"
                    && i.name == name
                    && i.namespace == ns
                    && !i.sensitive
                    && i.name != super::PROFILE_NAME
                    && (ir.handlers.iter().any(|h| h.inputs.contains(&i.id))
                        || ir.reactions.iter().any(|r| r.inputs.contains(&i.id)))
            })
        {
            self.signals
                .as_ref()
                .ok_or("missing signal enrollment")?
                .publish(request, &ir, &input.id)?;
            return Ok(binding.clone());
        }
        let controller = request["userInfo"]["username"]
            == "system:serviceaccount:kube-system:deployment-controller";
        if controller {
            if kind != "Deployment" || request["operation"] != "UPDATE" {
                return Err("unsupported deployment controller operation".into());
            }
            revision_only(&request["oldObject"], &request["object"])?;
        } else {
            principal(
                request,
                &policy.cluster.control_namespace,
                &identity.service_account_name,
                &self.service_account_uid,
            )?;
        }
        let resource = ir
            .resources
            .iter()
            .find(|r| r.kind == kind && r.name == name && r.namespace == ns)
            .ok_or("resource is outside reviewed scope")?;
        let baseline = if controller {
            &request["object"]
        } else {
            &request["oldObject"]
        };
        let desired =
            if resource.handler_output || ir.reactions.iter().any(|r| r.target == resource.id) {
                self.signals
                    .as_ref()
                    .ok_or("missing signal enrollment")?
                    .desired(request, &plan, resource, client, controller)
                    .await?
            } else {
                resource.desired.clone()
            };
        check_object(&desired, &request["object"], baseline)?;
        Ok(binding.clone())
    }
}

const REVISION: &str = "deployment.kubernetes.io/revision";

fn revision_only(old: &Value, new: &Value) -> Result<()> {
    let next = &new["metadata"]["annotations"][REVISION];
    if next
        .as_str()
        .and_then(|s| s.parse::<u64>().ok())
        .is_none_or(|v| v == 0)
    {
        return Err("invalid deployment revision".into());
    }
    let mut expected = old.clone();
    expected["metadata"]["annotations"][REVISION] = next.clone();
    let mut actual = new.clone();
    for obj in [&mut expected, &mut actual] {
        let meta = obj["metadata"].as_object_mut().ok_or("missing metadata")?;
        meta.remove("managedFields");
        // Updating a Deployment annotation may also advance its generation.
        meta.remove("generation");
    }
    if actual != expected {
        return Err("unexpected deployment controller change".into());
    }
    Ok(())
}

// Compare the whole object after allowing only the known v1.34 defaults.
// A new default from another server version is a hold until separately reviewed.
fn defaults(approved: &mut Value, proposed: &Value, values: &Value) -> Result<()> {
    let fields = approved.as_object_mut().ok_or("expected reviewed object")?;
    for (key, value) in values.as_object().ok_or("expected defaults")? {
        if proposed.get(key).is_some() && !fields.contains_key(key) {
            fields.insert(key.clone(), value.clone());
        }
    }
    Ok(())
}

fn ports(approved: &mut Value, proposed: &Value) -> Result<()> {
    if let Some(items) = approved["ports"].as_array_mut() {
        for (i, port) in items.iter_mut().enumerate() {
            defaults(
                port,
                &proposed["ports"][i],
                &serde_json::json!({"protocol":"TCP"}),
            )?;
        }
    }
    Ok(())
}

// A missing approved probe must stay missing. Only add fields the API
// defaults within the reviewed HTTP action, retaining its named or numeric port.
fn probe_defaults(container: &mut Value, actual: &Value, field: &str) -> Result<()> {
    let Some(probe) = container.get_mut(field) else {
        return Ok(());
    };
    defaults(
        probe,
        &actual[field],
        &serde_json::json!({
            "timeoutSeconds": 1, "periodSeconds": 10,
            "successThreshold": 1, "failureThreshold": 3
        }),
    )?;
    defaults(
        probe.get_mut("httpGet").ok_or("expected an HTTP probe")?,
        &actual[field]["httpGet"],
        &serde_json::json!({"scheme": "HTTP"}),
    )
}

fn deployment(approved: &mut Value, proposed: &Value) -> Result<()> {
    defaults(
        approved,
        proposed,
        &serde_json::json!({
            "strategy":{"type":"RollingUpdate","rollingUpdate":{"maxUnavailable":"25%", "maxSurge":"25%"}},
            "revisionHistoryLimit":10, "progressDeadlineSeconds":600
        }),
    )?;
    let pod = &mut approved["template"]["spec"];
    let actual = &proposed["template"]["spec"];
    defaults(
        pod,
        actual,
        &serde_json::json!({
            "restartPolicy":"Always", "terminationGracePeriodSeconds":30,
            "dnsPolicy":"ClusterFirst", "schedulerName":"default-scheduler"
        }),
    )?;
    let containers = pod["containers"]
        .as_array_mut()
        .ok_or("missing containers")?;
    for (i, container) in containers.iter_mut().enumerate() {
        let seen = &actual["containers"][i];
        defaults(
            container,
            seen,
            &serde_json::json!({
                "terminationMessagePath":"/dev/termination-log",
                "terminationMessagePolicy":"File", "imagePullPolicy":"IfNotPresent"
            }),
        )?;
        ports(container, seen)?;
        for field in ["readinessProbe", "livenessProbe"] {
            probe_defaults(container, seen, field)?;
        }
    }
    Ok(())
}

fn service(approved: &mut Value, proposed: &Value, old: &Value) -> Result<()> {
    ports(approved, proposed)?;
    defaults(
        approved,
        proposed,
        &serde_json::json!({
            "type":"ClusterIP", "sessionAffinity":"None", "internalTrafficPolicy":"Cluster",
            "ipFamilyPolicy":"SingleStack"
        }),
    )?;
    // The API allocates the Service IP before validating admission. Accept
    // exactly one consistent allocation and preserve it across updates.
    let allocation = if old.is_null() { proposed } else { old };
    let ip = allocation["clusterIP"]
        .as_str()
        .ok_or("missing allocation")?;
    let address: std::net::IpAddr = ip.parse()?;
    if address.is_unspecified() || address.is_loopback() || address.is_multicast() {
        return Err("unexpected Service IP".into());
    }
    let family = if address.is_ipv4() { "IPv4" } else { "IPv6" };
    approved["clusterIP"] = serde_json::json!(ip);
    approved["clusterIPs"] = serde_json::json!([ip]);
    approved["ipFamilies"] = serde_json::json!([family]);
    Ok(())
}

fn check_object(expected: &Value, actual: &Value, old: &Value) -> Result<()> {
    if actual["kind"] == "Service" && old.is_null() {
        let managers = actual["metadata"]["managedFields"]
            .as_array()
            .ok_or("missing Service managed fields")?;
        let mut witnessed = false;
        for entry in managers {
            let owned = &entry["fieldsV1"]["f:spec"];
            witnessed |= owned.get("f:ports").is_some();
            if ["f:clusterIP", "f:clusterIPs", "f:ipFamilies"]
                .iter()
                .any(|name| owned.get(*name).is_some())
            {
                return Err("explicit Service allocation".into());
            }
        }
        if !witnessed {
            return Err("unattributed Service".into());
        }
    }
    let mut approved = expected.clone();
    let mut proposed = actual.clone();
    let obj = proposed.as_object_mut().ok_or("empty submission")?;
    obj.remove("status");
    let meta = obj
        .get_mut("metadata")
        .and_then(Value::as_object_mut)
        .ok_or("missing metadata")?;
    for field in [
        "uid",
        "resourceVersion",
        "generation",
        "creationTimestamp",
        "managedFields",
    ] {
        meta.remove(field);
    }
    match expected["kind"].as_str() {
        Some("ConfigMap") => {}
        Some("Service") => service(&mut approved["spec"], &proposed["spec"], &old["spec"])?,
        Some("Deployment") => {
            if let Some(value) = old["metadata"]["annotations"].get(REVISION) {
                approved["metadata"]["annotations"][REVISION] = value.clone();
            }
            deployment(&mut approved["spec"], &proposed["spec"])?;
        }
        _ => return Err("unexpected workload kind".into()),
    }
    if proposed != approved {
        return Err("unapproved workload fields or default changes".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::check_object;
    use serde_json::{Value, json};

    #[test]
    fn kubernetes_only_defaults_the_reviewed_http_probe() {
        let deployment = |container: Value| {
            json!({
                "kind":"Deployment","metadata":{"name":"web"},
                "spec":{"template":{"spec":{"containers":[container]}}}
            })
        };
        let ports = json!([{"name":"http","containerPort":8080}]);
        let defaults = json!({
            "httpGet":{"path":"/","port":"http","scheme":"HTTP"},
            "periodSeconds":10,"failureThreshold":3,"successThreshold":1,"timeoutSeconds":1
        });
        let empty = deployment(json!({"ports":ports}));
        for field in ["readinessProbe", "livenessProbe"] {
            let reviewed =
                deployment(json!({"ports":ports, (field):{"httpGet":{"path":"/","port":"http"}}}));
            let admitted = deployment(json!({"ports":ports, (field):defaults}));
            for old in [&Value::Null, &admitted] {
                assert!(check_object(&reviewed, &admitted, old).is_ok());
                assert!(check_object(&empty, &admitted, old).is_err());
                assert!(check_object(&reviewed, &empty, old).is_err());
                for (name, value) in [
                    ("failureThreshold", json!(4)),
                    ("successThreshold", json!(true)),
                    ("timeoutSeconds", json!(2)),
                    ("periodSeconds", json!(1)),
                    ("terminationGracePeriodSeconds", json!(1)),
                    ("httpGet", json!({"path":"/","port":8080,"scheme":"HTTP"})),
                ] {
                    let mut changed = defaults.clone();
                    changed[name] = value;
                    let changed = deployment(json!({"ports":ports, (field):changed}));
                    assert!(
                        check_object(&reviewed, &changed, old).is_err(),
                        "{field}.{name}"
                    );
                }
            }
        }
    }
}
