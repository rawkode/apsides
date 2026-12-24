use super::*;

fn removal(kind: &str, resource: &str, name: &str) -> platform::ApprovedRemoval {
    let cluster_wide = kind == "CustomResourceDefinition";
    platform::ApprovedRemoval {
        claim: ProtectedClaim {
            identity: ResourceIdentity {
                api_group: if cluster_wide {
                    "apiextensions.k8s.io".into()
                } else {
                    String::new()
                },
                resource: resource.into(),
                namespace: if cluster_wide {
                    String::new()
                } else {
                    "other".into()
                },
                name: name.into(),
            },
            domain_id: "example".into(),
            generation_id: "generation-0".into(),
            transition_id: "transition-a".into(),
            state: ClaimState::Releasing,
            uid: Some("removed-uid".into()),
        },
        api_version: if cluster_wide {
            "apiextensions.k8s.io/v1".into()
        } else {
            "v1".into()
        },
        kind: kind.into(),
    }
}

fn live(uid: &str) -> Value {
    json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"old","namespace":"other","uid":uid,"resourceVersion":"42",
        "finalizers":["example.test/hold"],
        "managedFields":[{"apiVersion":"v1","fieldsType":"FieldsV1","fieldsV1":{"f:data":{}},"manager":"apsides-example","operation":"Apply"}]}})
}

/// A policy whose cleanup ceiling covers `removals`, and an activation naming them.
fn approved(
    plan: &CompiledPlan,
    removals: Vec<platform::ApprovedRemoval>,
) -> TestResult<(PolicyState, ActivationState)> {
    let mut policy = policy(plan);
    policy.cleanup_ceiling.capabilities = removals
        .iter()
        .flat_map(|removal| {
            let identity = &removal.claim.identity;
            ["get", "delete"].map(|verb| compiler_core::Capability {
                namespace: identity.namespace.clone(),
                api_group: identity.api_group.clone(),
                resource: identity.resource.clone(),
                subresource: None,
                verb: verb.into(),
                names: vec![identity.name.clone()],
            })
        })
        .collect();
    let mut activation = activation(plan, &policy, None)?;
    activation.approved_removals = removals;
    Ok((policy, activation))
}

fn authority_reads(policy: &PolicyState, activation: &ActivationState) -> TestResult<[Value; 2]> {
    Ok([
        control_object(
            "apsides-activation-example",
            activation,
            "activation-uid",
            "20",
        )?,
        control_object("apsides-policy-example", policy, "policy-uid", "19")?,
    ])
}

async fn run(
    policy: &PolicyState,
    activation: &ActivationState,
    plan: &CompiledPlan,
    replies: Vec<Value>,
) -> TestResult<(Vec<RuntimeCondition>, Vec<(Method, String, Value)>)> {
    let mut responses = authority_reads(policy, activation)?.to_vec();
    responses.extend(replies);
    let (client, calls) = wire(responses);
    let controller = controller(plan, activation, client)?;
    let authority = authority_of(&controller)?;
    let verified = authority.verify(plan).await?;
    let conditions = controller.remove_approved(authority, &verified).await?;
    let calls = calls.lock().map_err(|_| "calls mutex is poisoned")?;
    Ok((conditions, calls[2..].to_vec()))
}

#[tokio::test]
async fn deletes_the_approved_object_and_leaves_its_finalizers() -> TestResult {
    let plan = plan()?;
    let (policy, activation) = approved(&plan, vec![removal("ConfigMap", "configmaps", "old")])?;
    let [first, second] = authority_reads(&policy, &activation)?;
    let (conditions, calls) = run(
        &policy,
        &activation,
        &plan,
        vec![
            live("removed-uid"),
            first,
            second,
            live("removed-uid"),
            live("removed-uid"),
        ],
    )
    .await?;
    assert_eq!(
        calls.iter().map(|call| call.0.as_str()).collect::<Vec<_>>(),
        ["GET", "GET", "GET", "DELETE", "GET"]
    );
    let (_, path, body) = &calls[3];
    assert!(path.starts_with("/api/v1/namespaces/other/configmaps/old"));
    assert_eq!(
        body.get("preconditions"),
        Some(&json!({"uid":"removed-uid","resourceVersion":"42"}))
    );
    assert!(body.get("finalizers").is_none());
    assert_eq!(
        conditions,
        [RuntimeCondition {
            reason_code: "removal-pending".into(),
            resource_name: Some("old".into()),
        }]
    );
    Ok(())
}

#[tokio::test]
async fn never_deletes_a_replacement_or_an_object_it_does_not_own() -> TestResult {
    let plan = plan()?;
    let (policy, activation) = approved(&plan, vec![removal("ConfigMap", "configmaps", "old")])?;
    let mut unowned = live("removed-uid");
    unowned["metadata"]["managedFields"][0]["manager"] = json!("somebody-else");
    for (object, reason) in [
        (live("replacement-uid"), "removal-target-replaced"),
        (unowned, "removal-refused"),
    ] {
        let (conditions, calls) = run(&policy, &activation, &plan, vec![object]).await?;
        assert!(calls.iter().all(|call| call.0 == Method::GET));
        assert_eq!(conditions[0].reason_code, reason);
    }
    Ok(())
}

#[tokio::test]
async fn keeps_a_definition_until_the_objects_after_it_are_gone() -> TestResult {
    let plan = plan()?;
    let (policy, activation) = approved(
        &plan,
        vec![
            removal(
                "CustomResourceDefinition",
                "customresourcedefinitions",
                "widgets.example.test",
            ),
            removal("ConfigMap", "configmaps", "old"),
        ],
    )?;
    let mut deleting = live("removed-uid");
    deleting["metadata"]["deletionTimestamp"] = json!("2026-01-01T00:00:00Z");
    let (conditions, calls) = run(&policy, &activation, &plan, vec![deleting]).await?;
    assert_eq!(calls.len(), 1);
    assert!(calls[0].1.contains("/configmaps/old"));
    assert_eq!(conditions.len(), 1);
    Ok(())
}

#[tokio::test]
async fn rejects_an_activation_that_removes_more_than_it_may() -> TestResult {
    let plan = plan()?;
    let old = removal("ConfigMap", "configmaps", "old");
    let mut declared = old.clone();
    declared.claim.identity.namespace = "workload".into();
    declared.claim.identity.name = "config".into();
    let mut active = old.clone();
    active.claim.state = ClaimState::Active;
    let mut unprotected = old.clone();
    unprotected.claim.uid = None;
    for wrong in [declared, active, unprotected] {
        let (policy, activation) = approved(&plan, vec![wrong])?;
        assert!(run(&policy, &activation, &plan, vec![]).await.is_err());
    }
    // Outside the cleanup ceiling.
    let (mut policy, _) = approved(&plan, vec![old.clone()])?;
    policy.cleanup_ceiling.capabilities.clear();
    let mut activation = activation(&plan, &policy, None)?;
    activation.approved_removals = vec![old];
    assert!(run(&policy, &activation, &plan, vec![]).await.is_err());
    Ok(())
}
