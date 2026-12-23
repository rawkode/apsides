//! Reproduce controller startup in a single-threaded process. Landlock
//! restricts the calling thread. New threads inherit its restrictions, so
//! install the rules before V8 and Tokio create their worker pools.
//!
//! This binary owns main (`harness = false`). On unsupported kernels,
//! `landlock_fs.rs` checks that production startup fails closed. Here we
//! still exercise V8 and report which file checks had to be skipped.

mod common;

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use common::{
    LockdownOutcome, SPIKE_HTTPS_HOST, apply_deny_all_or_fail_closed, assert_file_open_denied,
    count_process_threads, handler_invocation, wrap_as_handler,
};

fn main() -> Result<(), String> {
    // Catch early worker creation before it can invalidate the test.
    let thread_count = count_process_threads().map_err(|err| err.to_string())?;
    if thread_count != 1 {
        return Err(format!(
            "expected exactly one thread before Landlock lockdown, found {thread_count}"
        ));
    }

    let status = apply_deny_all_or_fail_closed(true)?;
    let supported = status != LockdownOutcome::NotEnforced;
    eprintln!("[landlock-order] landlock status: {status:?} (supported={supported})");

    if supported {
        assert_file_open_denied("main thread, immediately after restrict_self")?;
    } else {
        eprintln!("[landlock-order] Landlock unsupported, skipping file-denial assertions");
    }

    engine::ensure_platform_initialized();

    if supported {
        assert_file_open_denied("main thread, after V8 platform init")?;
    }

    // Exercise the V8 worker pool under load before checking inheritance.
    run_gc_heavy_handler()?;

    if supported {
        let handle = std::thread::spawn(|| assert_file_open_denied("spawned std::thread"));
        handle
            .join()
            .map_err(|_panic| "spawned std::thread panicked".to_owned())??;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|err| format!("failed to build tokio runtime: {err}"))?;

    rt.block_on(async {
        if supported {
            tokio::spawn(async { assert_file_open_denied("tokio worker thread") })
                .await
                .map_err(|err| format!("tokio worker task panicked: {err}"))??;
        }

        // Only opt in on a runner with outbound network access.
        if std::env::var_os("APSIDES_SPIKE_NETWORK_TEST").is_some() {
            common::https_get_via_hickory(SPIKE_HTTPS_HOST).await?;
        } else {
            eprintln!(
                "[landlock-order] APSIDES_SPIKE_NETWORK_TEST not set; skipping the \
                 DNS+TCP(+TLS) leg. Set APSIDES_SPIKE_NETWORK_TEST=1 to run it."
            );
        }

        Ok::<(), String>(())
    })?;

    Ok(())
}

/// Exercise allocation pressure through the same watchdog as a deployed handler.
fn run_gc_heavy_handler() -> Result<(), String> {
    let usage = Arc::new(AtomicUsize::new(0));
    let bundle = wrap_as_handler(
        r#"
        for (let round = 0; round < 200; round++) {
            let chunks = [];
            for (let i = 0; i < 2000; i++) {
                chunks.push(new Uint8Array(1024));
            }
            chunks = null;
        }
        apsides.log("info", "pong-from-rust");
    "#,
    );
    let mut invocation = handler_invocation(&bundle);
    invocation.limits.timeout = Duration::from_secs(30);
    engine::invoke_handler_with_watchdog(invocation, &usage)
        .result
        .map(|_value| ())
        .map_err(|err| format!("GC-heavy handler failed under lockdown: {err}"))
}
