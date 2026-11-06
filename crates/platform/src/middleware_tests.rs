use crate::{
    MiddlewareApplied, MiddlewareState, RuntimeBinding, Versioned, middleware_context_value,
    middleware_desired_revision, middleware_run_identity,
};
use compiler_core::{Middleware, canonical_bytes};
use serde_json::json;
use workflow::{EffectOutcome, Journal};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn fixture() -> TestResult<(RuntimeBinding, Middleware)> {
    let binding = RuntimeBinding {
        domain_id: "example".into(),
        cluster_binding: "cluster".into(),
        generation_id: "generation-a".into(),
        build_digest: format!("sha256:{}", "1".repeat(64)),
        ir_digest: format!("sha256:{}", "2".repeat(64)),
        policy_digest: format!("sha256:{}", "3".repeat(64)),
        capability_digest: format!("sha256:{}", "4".repeat(64)),
        service_account_name: "runtime".into(),
        controller_image: format!("image@sha256:{}", "5".repeat(64)),
        max_handler_heap_bytes: 0,
    };
    let source = json!({"file":"app.tsx","line":1,"column":1});
    let middleware = serde_json::from_value(
        json!({"id":"rollout","target":{"id":"api","apiVersion":"apps/v1","kind":"Deployment","name":"api","namespace":"workload",
        "desired":{"apiVersion":"apps/v1","kind":"Deployment","metadata":{"name":"api","namespace":"workload"},"spec":{"replicas":3}},"lifecycle":{"deletionPolicy":"orphan"},"source":source},
        "module":"rollout.ts","export":"default","config":{"service":{"$resource":"public"}},
        "variants":[{"key":"green","resource":"api-green"},{"key":"blue","resource":"api-blue"}],
        "applyFields":["spec.replicas"],"services":["public"],"serviceReads":["public"],"egress":[],"bundleSha256":"a".repeat(64),"source":source}),
    )?;
    Ok((binding, middleware))
}

fn journal_text(journal: &Journal) -> TestResult<String> {
    Ok(String::from_utf8(journal.to_bytes()?)?)
}

#[test]
fn bootstrap_is_complete_and_revision_excludes_generation() -> TestResult {
    let (binding, middleware) = fixture()?;
    let state = MiddlewareState::initial(binding.clone(), &middleware)?;
    state.validate(&binding, &middleware)?;
    assert_eq!(state.selectors.len(), 1);
    assert_eq!(state.selectors[0].target_resource_id, None);
    let old = middleware_run_identity(&binding, &middleware)?;
    let mut next_binding = binding;
    next_binding.generation_id = "generation-b".into();
    let next = middleware_run_identity(&next_binding, &middleware)?;
    assert_eq!(old.desired_revision, next.desired_revision);
    assert_ne!(old.run_id, next.run_id);
    assert_eq!(
        old.config_digest,
        compiler_core::digest(&middleware_context_value(&middleware)?)?
    );
    let mut exported = middleware.clone();
    exported.export = "anotherStrategy".into();
    assert_ne!(
        middleware_desired_revision(&exported)?,
        old.desired_revision
    );
    let mut changed = middleware;
    changed.service_reads.push("preview".into());
    assert_ne!(middleware_desired_revision(&changed)?, old.desired_revision);
    Ok(())
}

#[test]
fn state_rejects_missing_foreign_and_unjournaled_evidence() -> TestResult {
    let (binding, middleware) = fixture()?;
    let state = MiddlewareState::initial(binding.clone(), &middleware)?;
    for mutation in 0..4 {
        let mut invalid = state.clone();
        match mutation {
            0 => invalid.selectors.clear(),
            1 => invalid.selectors[0].target_resource_id = Some("foreign".into()),
            2 => invalid.binding.generation_id = "other".into(),
            _ => invalid.applied.push(MiddlewareApplied {
                variant_id: "api-green".into(),
                uid: "uid".into(),
                generation: 1,
                replicas: 1,
                revision: middleware_desired_revision(&middleware)?,
            }),
        }
        assert!(invalid.validate(&binding, &middleware).is_err());
    }
    Ok(())
}

#[test]
fn apply_receipt_is_atomic_and_exactly_bound_to_journal_completion() -> TestResult {
    let (binding, middleware) = fixture()?;
    let identity = middleware_run_identity(&binding, &middleware)?;
    let args = canonical_bytes(&json!({"op":"apply","variantId":"api-green","replicas":1}))?;
    let journal = Journal::new(identity.clone())?
        .prepare_call(0, 0, "variant.apply", &args)?
        .dispatch_call(1, 0, "variant.apply", &args)?;
    let mut previous = MiddlewareState::initial(binding.clone(), &middleware)?;
    previous.journal = Some(journal_text(&journal)?);
    let applied = MiddlewareApplied {
        variant_id: "api-green".into(),
        uid: "pod-owner".into(),
        generation: 7,
        replicas: 1,
        revision: identity.desired_revision,
    };
    let mut result = serde_json::to_value(&applied)?;
    result["type"] = "applied".into();
    let completed = journal.complete_call(
        2,
        0,
        "variant.apply",
        &args,
        EffectOutcome::Success(canonical_bytes(&result)?),
    )?;
    let mut next = previous.clone();
    next.journal = Some(journal_text(&completed)?);
    next.applied = vec![applied];
    next.validate(&binding, &middleware)?;
    crate::middleware_store::validate_journal_progress(&binding, &middleware, &previous, &next)?;
    let mut forged = next.clone();
    forged.applied[0].uid = "replacement".into();
    assert!(
        crate::middleware_store::validate_journal_progress(
            &binding,
            &middleware,
            &previous,
            &forged
        )
        .is_err()
    );
    forged = next.clone();
    forged.selectors[0].target_resource_id = Some("api-green".into());
    assert!(
        crate::middleware_store::validate_journal_progress(
            &binding,
            &middleware,
            &previous,
            &forged
        )
        .is_err()
    );
    forged = next.clone();
    forged.applied[0].replicas = 10_001;
    assert!(forged.validate(&binding, &middleware).is_err());
    assert!(
        crate::middleware_store::validate_journal_progress(&binding, &middleware, &next, &previous)
            .is_err()
    );
    Ok(())
}

#[test]
fn successful_revision_requires_matching_terminal_success() -> TestResult {
    let (binding, middleware) = fixture()?;
    let identity = middleware_run_identity(&binding, &middleware)?;
    let initial = MiddlewareState::initial(binding, &middleware)?;
    let mut next = initial.clone();
    next.last_successful_revision = Some(identity.desired_revision.clone());
    assert!(next.validate_success_change(&initial, &middleware).is_err());
    let journal = Journal::new(identity)?;
    next.journal = Some(journal_text(&journal)?);
    assert!(next.validate_success_change(&initial, &middleware).is_err());
    let finished = journal.replay()?.finish(0, false)?;
    next.journal = Some(journal_text(&finished)?);
    assert!(next.validate_success_change(&initial, &middleware).is_err());
    next.journal = Some(journal_text(&journal.replay()?.finish(0, true)?)?);
    next.validate_success_change(&initial, &middleware)?;
    next.last_successful_revision = None;
    assert!(next.validate_success_change(&initial, &middleware).is_err());
    Ok(())
}

#[cfg(feature = "deployer")]
#[test]
fn handoff_preserves_routes_and_success_but_rejects_every_unresolved_run() -> TestResult {
    let (binding, middleware) = fixture()?;
    let identity = middleware_run_identity(&binding, &middleware)?;
    let journal = Journal::new(identity.clone())?;
    let mut state = MiddlewareState::initial(binding.clone(), &middleware)?;
    let mut successor = binding;
    successor.generation_id = "generation-b".into();
    let prepared = journal.prepare_call(0, 0, "service.route", b"arguments")?;
    let dispatched = prepared.dispatch_call(1, 0, "service.route", b"arguments")?;
    let unknown = dispatched.mark_unknown(2, 0, "service.route", b"arguments")?;
    for unresolved in [&journal, &prepared, &dispatched, &unknown] {
        state.journal = Some(journal_text(unresolved)?);
        assert!(crate::middleware_stage::successor_state(&state, &successor, &middleware).is_err());
    }
    state.journal = Some(journal_text(&journal.replay()?.finish(0, true)?)?);
    state.selectors[0].target_resource_id = Some("api-green".into());
    state.last_successful_revision = Some(identity.desired_revision);
    let next = crate::middleware_stage::successor_state(&state, &successor, &middleware)?;
    assert_eq!(next.selectors, state.selectors);
    assert_eq!(
        next.last_successful_revision,
        state.last_successful_revision
    );
    assert!(next.journal.is_none() && next.applied.is_empty());
    Ok(())
}

#[cfg(feature = "deployer")]
#[test]
fn prequiescence_handoff_requires_settled_no_journal_revision() -> TestResult {
    let (binding, middleware) = fixture()?;
    let mut previous = MiddlewareState::initial(binding.clone(), &middleware)?;
    let mut successor = binding;
    successor.generation_id = "generation-b".into();
    assert!(crate::middleware_stage::successor_state(&previous, &successor, &middleware).is_err());
    previous.last_successful_revision = Some(format!("sha256:{}", "f".repeat(64)));
    assert!(crate::middleware_stage::successor_state(&previous, &successor, &middleware).is_err());
    previous.last_successful_revision = Some(previous.generation_desired_revision.clone());
    let settled = crate::middleware_stage::successor_state(&previous, &successor, &middleware)?;
    assert_eq!(
        settled.last_successful_revision.as_ref(),
        Some(&settled.generation_desired_revision)
    );
    let mut changed = middleware;
    changed.config = json!({"changed":true});
    let pending = crate::middleware_stage::successor_state(&previous, &successor, &changed)?;
    assert_ne!(
        pending.last_successful_revision.as_ref(),
        Some(&pending.generation_desired_revision)
    );
    let mut third = successor;
    third.generation_id = "generation-c".into();
    assert!(crate::middleware_stage::successor_state(&pending, &third, &changed).is_err());
    Ok(())
}

#[tokio::test]
#[allow(clippy::option_if_let_else)]
async fn secret_cas_rejects_stale_versions_and_replaced_uids() -> TestResult {
    use http::{Request, Response, StatusCode};
    use http_body_util::BodyExt;
    use kube::{Client, client::Body};
    use std::{
        convert::Infallible,
        sync::{Arc, Mutex},
    };
    let (binding, middleware) = fixture()?;
    let state = MiddlewareState::initial(binding, &middleware)?;
    let name = "apsides-workflow-example-rollout";
    let mut secret = crate::middleware_store::secret_object(name, "control", &state)?;
    secret.metadata.uid = Some("state-uid".into());
    secret.metadata.resource_version = Some("1".into());
    let shared = Arc::new(Mutex::new(secret));
    let data = Arc::clone(&shared);
    let client = Client::new(
        tower::service_fn(move |request: Request<Body>| {
            let data = Arc::clone(&data);
            async move {
                let method = request.method().clone();
                let bytes = request
                    .into_body()
                    .collect()
                    .await
                    .map(http_body_util::Collected::to_bytes)
                    .unwrap_or_default();
                let response = if let Ok(mut current) = data.lock() {
                    if method == http::Method::PUT {
                        match serde_json::from_slice::<k8s_openapi::api::core::v1::Secret>(&bytes) {
                        Ok(mut proposed) if proposed.metadata.uid == current.metadata.uid && proposed.metadata.resource_version == current.metadata.resource_version => {
                            proposed.metadata.resource_version = Some("2".into()); *current = proposed;
                            (StatusCode::OK, serde_json::to_vec(&*current).unwrap_or_default())
                        }
                        _ => (StatusCode::CONFLICT, br#"{"kind":"Status","apiVersion":"v1","status":"Failure","reason":"Conflict","code":409}"#.to_vec()),
                    }
                    } else {
                        (
                            StatusCode::OK,
                            serde_json::to_vec(&*current).unwrap_or_default(),
                        )
                    }
                } else {
                    (StatusCode::INTERNAL_SERVER_ERROR, vec![])
                };
                let mut reply = Response::new(Body::from(response.1));
                *reply.status_mut() = response.0;
                Ok::<_, Infallible>(reply)
            }
        }),
        "control",
    );
    let first = crate::middleware_store::read(&client, "control", name, "state-uid").await?;
    let updated =
        crate::middleware_store::replace(&client, "control", name, &first, &state).await?;
    assert_eq!(updated.resource_version, "2");
    assert!(
        crate::middleware_store::replace(&client, "control", name, &first, &state)
            .await
            .is_err()
    );
    shared.lock().map_err(|_| "fixture mutex")?.metadata.uid = Some("replacement".into());
    assert!(
        crate::middleware_store::read(&client, "control", name, "state-uid")
            .await
            .is_err()
    );
    let obsolete = Versioned {
        value: state.clone(),
        uid: "state-uid".into(),
        resource_version: "2".into(),
    };
    assert!(
        crate::middleware_store::replace(&client, "control", name, &obsolete, &state)
            .await
            .is_err()
    );
    Ok(())
}
