use std::time::Duration;

use engine::{
    EgressPolicy, FIXTURE_ACKNOWLEDGEMENT, FixtureEgressOverride, Limits, MiddlewareCommand,
    MiddlewareContext, MiddlewareEffect, MiddlewareError, MiddlewareInvocation, MiddlewareOrigin,
    MiddlewareOutcome, MiddlewareProgress, MiddlewareSuccess, MiddlewareVariant,
    fetch_middleware_checked, invoke_middleware_with_watchdog,
    test_support::{FIXTURE_HOST, HttpsFixtureServer},
};
use sha2::{Digest, Sha256};
use workflow::{EffectOutcome, Journal, RunIdentity, RunStatus};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn revision() -> String {
    format!("sha256:{}", "3".repeat(64))
}

fn applied(variant_id: &str, replicas: u32) -> MiddlewareSuccess {
    MiddlewareSuccess::Applied {
        variant_id: variant_id.into(),
        uid: "uid-1".into(),
        generation: 7,
        replicas,
        revision: revision(),
    }
}

fn context() -> MiddlewareContext {
    MiddlewareContext {
        target_replicas: 3,
        variants: ["blue", "green"]
            .into_iter()
            .map(|key| MiddlewareVariant {
                key: key.into(),
                id: format!("api-{key}"),
                name: format!("api-{key}"),
                revision: revision(),
            })
            .collect(),
        service_reads: vec!["frontend".into()],
        services: vec!["frontend".into()],
        config: serde_json::json!({"service":{"$resource":"frontend"},"prometheusUrl":"https://metrics.example.com"}),
        egress: vec![MiddlewareOrigin {
            host: "metrics.example.com".into(),
            port: 443,
        }],
    }
}

fn new_journal(bundle: &str, context: &MiddlewareContext) -> TestResult<Journal> {
    Ok(Journal::new(RunIdentity {
        cluster_binding: "cluster-a".into(),
        domain_id: "catalog".into(),
        middleware_id: "api-middleware".into(),
        target_id: "api".into(),
        run_id: "run-42".into(),
        generation_id: "generation-3".into(),
        bundle_sha256: format!("{:x}", Sha256::digest(bundle.as_bytes())),
        config_digest: context.digest()?,
        desired_revision: revision(),
    })?)
}

fn invoke(
    bundle: &str,
    context: &MiddlewareContext,
    journal: &Journal,
) -> Result<MiddlewareOutcome, MiddlewareError> {
    invoke_middleware_with_watchdog(MiddlewareInvocation {
        bundle,
        export: "rollout",
        context: context.clone(),
        journal: journal.clone(),
        limits: Limits {
            timeout: Duration::from_secs(5),
            max_heap_bytes: 64 * 1024 * 1024,
            max_array_buffer_bytes: 16 * 1024 * 1024,
            max_fetch_bytes_total: 0,
            max_concurrent_fetches: 0,
        },
    })
}

fn command(
    bundle: &str,
    context: &MiddlewareContext,
    journal: &Journal,
) -> TestResult<MiddlewareCommand> {
    match invoke(bundle, context, journal)? {
        MiddlewareOutcome::Command(command) => Ok(command),
        MiddlewareOutcome::Finished(_) => Err("expected command".into()),
    }
}

fn complete_call(
    journal: &Journal,
    command: &MiddlewareCommand,
    success: &MiddlewareSuccess,
) -> TestResult<Journal> {
    let args = command.effect.arguments()?;
    let op = command.effect.operation();
    let prepared = journal.prepare_call(journal.revision(), command.index, op, &args)?;
    let dispatched = prepared.dispatch_call(prepared.revision(), command.index, op, &args)?;
    Ok(dispatched.complete_call(
        dispatched.revision(),
        command.index,
        op,
        &args,
        success.outcome_for(&command.effect)?,
    )?)
}

#[test]
fn fractional_config_is_decoded_before_the_user_handler_runs() -> TestResult {
    let bundle = r#"
export async function rollout(ctx) {
  const values = ctx.config.values;
  if (values[0] !== 0.01 || values[1] !== Number.MIN_VALUE ||
      values[2] !== Number.MAX_VALUE || values[3] !== 9007199254740992 ||
      !Object.is(values[4], -0) || !Object.is(values[5], 0) || values[6] !== 3 ||
      !Object.isFrozen(values)) throw Error("incorrect decoded config");
}

"#;
    let mut context = context();
    context.config["values"] = serde_json::json!([
        {"$number":"3f847ae147ae147b"},
        {"$number":"0000000000000001"},
        {"$number":"7fefffffffffffff"},
        {"$number":"4340000000000000"},
        {"$number":"8000000000000000"},
        0,
        3
    ]);
    let mut positive_zero = context.clone();
    positive_zero.config["values"][4] = serde_json::json!(0);
    assert_ne!(context.digest()?, positive_zero.digest()?);
    let journal = new_journal(bundle, &context)?;
    match invoke(bundle, &context, &journal)? {
        MiddlewareOutcome::Finished(final_journal) => {
            assert_eq!(final_journal.status(), RunStatus::Succeeded);
        }
        MiddlewareOutcome::Command(_) => return Err("unexpected command".into()),
    }
    Ok(())
}

#[test]
fn author_workflow_replays_scoped_effects_without_executing_them() -> TestResult {
    let bundle = r#"
export async function rollout(ctx) {
  const [blue, green] = ctx.target.variants("blue", "green");
  const service = ctx.resource(ctx.config.service);
  const active = await service.target([blue, green]);
  if (active !== green) throw Error("wrong active handle");
  await blue.apply({ replicas: 1 });
  await blue.ready();
  await ctx.sleep(2000);
  const response = await ctx.fetch(ctx.config.prometheusUrl + "/api/v1/query?query=up");
  if (!response.ok || !(await response.json()).healthy) throw Error("bad metric");
  await service.routeTo(blue);
}
"#;
    let context = context();
    let mut journal = new_journal(bundle, &context)?;

    let target = command(bundle, &context, &journal)?;
    assert_eq!(target.progress, MiddlewareProgress::New);
    assert_eq!(
        target.effect,
        MiddlewareEffect::ServiceTarget {
            service_id: "frontend".into(),
            candidates: vec!["api-blue".into(), "api-green".into()]
        }
    );
    journal = complete_call(
        &journal,
        &target,
        &MiddlewareSuccess::Target {
            variant_id: Some("api-green".into()),
        },
    )?;

    let apply = command(bundle, &context, &journal)?;
    assert_eq!(
        apply.effect,
        MiddlewareEffect::Apply {
            variant_id: "api-blue".into(),
            replicas: Some(1)
        }
    );
    journal = complete_call(&journal, &apply, &applied("api-blue", 1))?;

    let ready = command(bundle, &context, &journal)?;
    assert_eq!(
        ready.effect,
        MiddlewareEffect::Ready {
            variant_id: "api-blue".into()
        }
    );
    journal = complete_call(&journal, &ready, &MiddlewareSuccess::Unit)?;

    let timer = command(bundle, &context, &journal)?;
    assert_eq!(timer.effect, MiddlewareEffect::Sleep { millis: 2000 });
    journal = journal.start_timer(journal.revision(), timer.index, 2000, 1000)?;
    assert_eq!(
        command(bundle, &context, &journal)?.progress,
        MiddlewareProgress::Waiting {
            deadline_millis: 3000
        }
    );
    journal = journal.complete_timer(journal.revision(), timer.index, 2000, 3000)?;

    let fetch = command(bundle, &context, &journal)?;
    assert_eq!(
        fetch.effect,
        MiddlewareEffect::Fetch {
            url: "https://metrics.example.com/api/v1/query?query=up".into()
        }
    );
    journal = complete_call(
        &journal,
        &fetch,
        &MiddlewareSuccess::Fetch {
            status: 200,
            body: "{\"healthy\":true}".into(),
        },
    )?;

    let route = command(bundle, &context, &journal)?;
    assert_eq!(
        route.effect,
        MiddlewareEffect::ServiceRoute {
            service_id: "frontend".into(),
            variant_id: "api-blue".into()
        }
    );
    journal = complete_call(&journal, &route, &MiddlewareSuccess::Unit)?;
    match invoke(bundle, &context, &journal)? {
        MiddlewareOutcome::Finished(final_journal) => {
            assert_eq!(final_journal.status(), RunStatus::Succeeded);
        }
        MiddlewareOutcome::Command(_) => return Err("unexpected extra command".into()),
    }
    Ok(())
}

#[test]
fn caught_suspension_and_parallel_calls_cannot_issue_a_second_effect() -> TestResult {
    let bundle = r#"
export async function rollout(ctx) {
  const [blue, green] = ctx.target.variants("blue", "green");
  try { await Promise.all([blue.apply({ replicas: 1 }), green.apply({ replicas: 2 })]); } catch (_) {}
  try { await apsides.fetch("https://metrics.example.com"); } catch (_) {}
  try { await ctx.resource(ctx.config.service).routeTo(green); } catch (_) {}
}
"#;
    let context = context();
    let journal = new_journal(bundle, &context)?;
    let result = command(bundle, &context, &journal)?;
    assert_eq!(result.index, 0);
    assert_eq!(
        result.effect,
        MiddlewareEffect::Apply {
            variant_id: "api-blue".into(),
            replicas: Some(1)
        }
    );
    Ok(())
}

#[test]
fn caught_replay_mismatch_and_early_return_are_rejected() -> TestResult {
    let bundle = r#"
export async function rollout(ctx) {
  const [blue] = ctx.target.variants("blue");
  try { await blue.apply({ replicas: 1 }); } catch (_) {}
}

"#;
    let context = context();
    let mut journal = new_journal(bundle, &context)?;
    let wrong = MiddlewareEffect::Apply {
        variant_id: "api-green".into(),
        replicas: Some(1),
    };
    let wrong_args = wrong.arguments()?;
    journal = journal.prepare_call(0, 0, wrong.operation(), &wrong_args)?;
    journal = journal.dispatch_call(1, 0, wrong.operation(), &wrong_args)?;
    journal = journal.complete_call(
        2,
        0,
        wrong.operation(),
        &wrong_args,
        applied("api-green", 1).outcome()?,
    )?;
    assert!(matches!(
        invoke(bundle, &context, &journal),
        Err(MiddlewareError::ReplayRejected)
    ));

    let right = MiddlewareEffect::Apply {
        variant_id: "api-blue".into(),
        replicas: Some(1),
    };
    let right_args = right.arguments()?;
    let mut journal = new_journal(bundle, &context)?;
    journal = journal.prepare_call(0, 0, right.operation(), &right_args)?;
    journal = journal.dispatch_call(1, 0, right.operation(), &right_args)?;
    journal = journal.complete_call(
        2,
        0,
        right.operation(),
        &right_args,
        applied("api-blue", 1).outcome()?,
    )?;
    journal = journal.prepare_call(3, 1, "later", b"recorded")?;
    journal = journal.dispatch_call(4, 1, "later", b"recorded")?;
    journal = journal.complete_call(
        5,
        1,
        "later",
        b"recorded",
        EffectOutcome::Success(Vec::new()),
    )?;
    assert!(matches!(
        invoke(bundle, &context, &journal),
        Err(MiddlewareError::ReplayRejected)
    ));
    Ok(())
}

#[test]
fn applied_receipt_is_bound_to_call_and_run_revision() -> TestResult {
    let bundle = "export async function rollout(ctx) { const [blue] = ctx.target.variants('blue'); await blue.apply(); }";
    let context = context();
    let journal = new_journal(bundle, &context)?;
    let call = command(bundle, &context, &journal)?;
    assert!(MiddlewareSuccess::Unit.outcome_for(&call.effect).is_err());
    assert!(applied("api-green", 3).outcome_for(&call.effect).is_err());
    let prepared =
        journal.prepare_call(0, 0, call.effect.operation(), &call.effect.arguments()?)?;
    let dispatched =
        prepared.dispatch_call(1, 0, call.effect.operation(), &call.effect.arguments()?)?;
    for receipt in [
        applied("api-blue", 1),
        MiddlewareSuccess::Applied {
            variant_id: "api-blue".into(),
            uid: "uid-1".into(),
            generation: 7,
            replicas: 3,
            revision: format!("sha256:{}", "4".repeat(64)),
        },
    ] {
        let journal = dispatched.complete_call(
            2,
            0,
            call.effect.operation(),
            &call.effect.arguments()?,
            receipt.outcome_for(&call.effect)?,
        )?;
        assert!(matches!(
            invoke(bundle, &context, &journal),
            Err(MiddlewareError::ReplayRejected)
        ));
    }
    let journal = dispatched.complete_call(
        2,
        0,
        call.effect.operation(),
        &call.effect.arguments()?,
        applied("api-blue", 3).outcome_for(&call.effect)?,
    )?;
    assert!(matches!(
        invoke(bundle, &context, &journal),
        Ok(MiddlewareOutcome::Finished(_))
    ));
    Ok(())
}

#[test]
fn nondeterministic_globals_and_legacy_io_are_unavailable() -> TestResult {
    let bundle = r#"
export async function rollout(ctx) {
  if (typeof Date !== "undefined" || typeof Intl !== "undefined" || typeof performance !== "undefined" || typeof Temporal !== "undefined" || typeof crypto !== "undefined" || typeof WeakRef !== "undefined" || typeof FinalizationRegistry !== "undefined") throw Error("ambient globals remain");
  let denied = false; try { Math.random(); } catch (_) { denied = true; }
  if (!denied || typeof Deno !== "undefined" || typeof apsides.fetch !== "undefined" || typeof apsides.writeOutput !== "undefined") throw Error("sandbox bypass");
  if (!Object.isFrozen(ctx) || !Object.isFrozen(ctx.config) || !Object.isFrozen(ctx.target)) throw Error("context is mutable");
}
"#;
    let context = context();
    let journal = new_journal(bundle, &context)?;
    match invoke(bundle, &context, &journal)? {
        MiddlewareOutcome::Finished(journal) => assert_eq!(journal.status(), RunStatus::Succeeded),
        MiddlewareOutcome::Command(_) => return Err("unexpected command".into()),
    }
    Ok(())
}

#[test]
fn forged_references_unapproved_origins_and_changed_bindings_fail_closed() -> TestResult {
    let bundle = r#"
export async function rollout(ctx) {
  try { ctx.resource({ $resource: "frontend" }); throw Error("forged ref accepted"); } catch (_) {}
  try { await ctx.fetch("https://other.example.com/query"); } catch (_) {}
}
"#;
    let context = context();
    let journal = new_journal(bundle, &context)?;
    assert!(matches!(
        invoke(bundle, &context, &journal),
        Err(MiddlewareError::ReplayRejected)
    ));
    let mut changed = context.clone();
    changed.target_replicas = 9;
    assert!(matches!(
        invoke(bundle, &changed, &journal),
        Err(MiddlewareError::InvalidContext)
    ));
    assert!(matches!(
        invoke("export async function rollout() {}", &context, &journal),
        Err(MiddlewareError::InvalidBundle)
    ));
    Ok(())
}

#[test]
fn completed_failures_rethrow_to_user_code_without_exposing_values_in_diagnostics() -> TestResult {
    let bundle = r#"
export async function rollout(ctx) {
  try { await ctx.fetch(ctx.config.prometheusUrl); }
  catch (error) { if (error.code !== "TIMEOUT") throw Error("wrong code"); }
}
"#;
    let context = context();
    let mut journal = new_journal(bundle, &context)?;
    let fetch = command(bundle, &context, &journal)?;
    let args = fetch.effect.arguments()?;
    journal = journal.prepare_call(0, 0, fetch.effect.operation(), &args)?;
    journal = journal.dispatch_call(1, 0, fetch.effect.operation(), &args)?;
    journal = journal.complete_call(
        2,
        0,
        fetch.effect.operation(),
        &args,
        EffectOutcome::Failure(b"TIMEOUT".to_vec()),
    )?;
    match invoke(bundle, &context, &journal)? {
        MiddlewareOutcome::Finished(journal) => assert_eq!(journal.status(), RunStatus::Succeeded),
        MiddlewareOutcome::Command(_) => return Err("unexpected command".into()),
    }
    Ok(())
}

#[test]
fn an_unhandled_metric_gate_failure_finishes_the_run_as_failed() -> TestResult {
    let bundle = r#"
export async function rollout(ctx) {
  const response = await ctx.fetch(ctx.config.prometheusUrl);
  if (!(await response.json()).healthy) throw Error("metric gate failed");
  const [blue] = ctx.target.variants("blue");
  await ctx.resource(ctx.config.service).routeTo(blue);
}
"#;
    let context = context();
    let journal = new_journal(bundle, &context)?;
    let fetch = command(bundle, &context, &journal)?;
    let journal = complete_call(
        &journal,
        &fetch,
        &MiddlewareSuccess::Fetch {
            status: 200,
            body: "{\"healthy\":false}".into(),
        },
    )?;
    match invoke(bundle, &context, &journal)? {
        MiddlewareOutcome::Finished(journal) => assert_eq!(journal.status(), RunStatus::Failed),
        MiddlewareOutcome::Command(_) => return Err("gate failure issued a later command".into()),
    }
    Ok(())
}

#[test]
fn prepared_dispatched_and_unknown_effects_return_distinct_progress() -> TestResult {
    let bundle = r#"
export async function rollout(ctx) { const [blue] = ctx.target.variants("blue"); await blue.apply({ replicas: 1 }); }
"#;
    let context = context();
    let journal = new_journal(bundle, &context)?;
    let effect = command(bundle, &context, &journal)?;
    let args = effect.effect.arguments()?;
    let prepared = journal.prepare_call(0, 0, effect.effect.operation(), &args)?;
    assert_eq!(
        command(bundle, &context, &prepared)?.progress,
        MiddlewareProgress::Prepared
    );
    let dispatched = prepared.dispatch_call(1, 0, effect.effect.operation(), &args)?;
    assert_eq!(
        command(bundle, &context, &dispatched)?.progress,
        MiddlewareProgress::Dispatched
    );
    let unknown = dispatched.mark_unknown(2, 0, effect.effect.operation(), &args)?;
    assert_eq!(
        command(bundle, &context, &unknown)?.progress,
        MiddlewareProgress::Unknown
    );
    Ok(())
}

#[test]
fn checked_host_fetch_reuses_tls_and_does_not_follow_redirects() -> TestResult {
    let server = HttpsFixtureServer::start(
        b"HTTP/1.1 302 Found\r\nLocation: https://other.example/\r\nContent-Length: 0\r\n\r\n",
    )?;
    let egress = EgressPolicy {
        allowed: vec![(FIXTURE_HOST.into(), server.addr.port())],
        resolver_override: Some(std::collections::HashMap::from([(
            FIXTURE_HOST.into(),
            vec![server.addr.ip()],
        )])),
        fixture_trust_anchor: Some(FixtureEgressOverride {
            acknowledgement: FIXTURE_ACKNOWLEDGEMENT.into(),
            trust_anchor_der: server.ca_der.clone(),
        }),
    };
    let result = fetch_middleware_checked(
        &format!("https://{FIXTURE_HOST}:{}/query", server.addr.port()),
        egress,
        None,
        Duration::from_secs(5),
    )?;
    match result {
        MiddlewareSuccess::Fetch { status, body } => {
            assert_eq!(status, 302);
            assert!(body.is_empty());
        }
        _ => return Err("unexpected result".into()),
    }
    server.join()?;
    Ok(())
}

#[test]
fn checked_host_fetch_rejects_unauthorized_origin_and_private_dns() {
    assert!(matches!(
        fetch_middleware_checked(
            "https://example.com/",
            EgressPolicy::default(),
            None,
            Duration::from_secs(1)
        ),
        Err(MiddlewareError::InvalidEffect)
    ));
    let egress = EgressPolicy {
        allowed: vec![("example.com".into(), 443)],
        resolver_override: Some(std::collections::HashMap::from([(
            "example.com".into(),
            vec![std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)],
        )])),
        fixture_trust_anchor: None,
    };
    assert!(matches!(
        fetch_middleware_checked("https://example.com/", egress, None, Duration::from_secs(1)),
        Err(MiddlewareError::FetchFailed)
    ));
}

#[test]
fn read_only_service_handle_cannot_route_even_through_an_aliased_method() -> TestResult {
    let read = r#"
export async function rollout(ctx) {
  const [blue] = ctx.target.variants("blue");
  await ctx.resource(ctx.config.service).target([blue]);
}
"#;
    let mut context = context();
    context.services.clear();
    let journal = new_journal(read, &context)?;
    let effect = command(read, &context, &journal)?;
    assert_eq!(
        effect.effect,
        MiddlewareEffect::ServiceTarget {
            service_id: "frontend".into(),
            candidates: vec!["api-blue".into()]
        }
    );

    let route = r#"
export async function rollout(ctx) {
  const [blue] = ctx.target.variants("blue");
  const service = ctx.resource(ctx.config.service);
  const change = service.routeTo;
  try { await change(blue); } catch (_) {}
}
"#;
    let journal = new_journal(route, &context)?;
    assert!(matches!(
        invoke(route, &context, &journal),
        Err(MiddlewareError::ReplayRejected)
    ));
    Ok(())
}

#[test]
fn a_forged_reference_is_not_a_valid_context_handle() -> TestResult {
    let bundle = r#"
export async function rollout(ctx) {
  let accepted = false;
  try { ctx.resource({ $resource: "frontend" }); accepted = true; } catch (_) {}
  if (accepted) throw Error("forged reference was accepted");
}
"#;
    let context = context();
    let journal = new_journal(bundle, &context)?;
    match invoke(bundle, &context, &journal)? {
        MiddlewareOutcome::Finished(journal) => assert_eq!(journal.status(), RunStatus::Succeeded),
        MiddlewareOutcome::Command(_) => return Err("unexpected effect".into()),
    }
    Ok(())
}

#[test]
fn middleware_watchdog_stops_an_infinite_loop_without_stopping_later_invocations() -> TestResult {
    let bundle = "export async function rollout() { while (true) {} }";
    let context = context();
    let journal = new_journal(bundle, &context)?;
    let start = std::time::Instant::now();
    let result = invoke_middleware_with_watchdog(MiddlewareInvocation {
        bundle,
        export: "rollout",
        context: context.clone(),
        journal,
        limits: Limits {
            timeout: Duration::from_millis(200),
            max_heap_bytes: 64 * 1024 * 1024,
            max_array_buffer_bytes: 16 * 1024 * 1024,
            max_fetch_bytes_total: 0,
            max_concurrent_fetches: 0,
        },
    });
    assert!(matches!(result, Err(MiddlewareError::IsolateFailed)));
    assert!(start.elapsed() < Duration::from_secs(5));

    let next_bundle = "export async function rollout() {}";
    let next = new_journal(next_bundle, &context)?;
    match invoke(next_bundle, &context, &next)? {
        MiddlewareOutcome::Finished(journal) => assert_eq!(journal.status(), RunStatus::Succeeded),
        MiddlewareOutcome::Command(_) => return Err("unexpected follow-up command".into()),
    }
    Ok(())
}
