//! Check the per-thread Landlock contract. The separate `landlock_order`
//! binary starts in a single thread and tests inheritance by V8 and Tokio.

mod common;

use common::{LockdownOutcome, apply_deny_all_or_fail_closed, assert_file_open_denied};

#[test]
fn fails_closed_without_escape_hatch_iff_landlock_is_unsupported() -> Result<(), String> {
    let detected = apply_deny_all_or_fail_closed(true)?;
    let supported = detected != LockdownOutcome::NotEnforced;
    eprintln!("[landlock] kernel support detected: {supported} (status = {detected:?})");

    let strict = apply_deny_all_or_fail_closed(false);
    if strict.is_ok() != supported {
        return Err(format!(
            "fail-closed contract violated: supported={supported}, \
             strict (no escape hatch) result={strict:?}"
        ));
    }
    Ok(())
}

#[test]
fn deny_all_blocks_file_access_iff_actually_enforced() -> Result<(), String> {
    let status = apply_deny_all_or_fail_closed(true)?;

    match status {
        LockdownOutcome::NotEnforced => {
            eprintln!("[landlock] Landlock unsupported here; not asserting on file access");
            Ok(())
        }
        LockdownOutcome::Enforced | LockdownOutcome::PartiallyEnforced => {
            assert_file_open_denied("main thread (per-thread restrict_self)")
        }
    }
}

#[test]
fn handler_can_fetch_over_https_after_lockdown() -> Result<(), String> {
    apply_deny_all_or_fail_closed(true)?;
    common::fetch_under_lockdown()
}
