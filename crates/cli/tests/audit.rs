//! Audit commands must not bootstrap or repair the metadata store.
use serde_json::json;
use std::{fs, path::Path, process::Command};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const TOKEN: &str = "audit-credential-canary-01";

/// Run `aps audit` against an unreachable cluster and return its diagnostic.
fn audit(directory: &Path, database: Option<&Path>) -> TestResult<String> {
    let kubeconfig = directory.join("kubeconfig.json");
    fs::write(
        &kubeconfig,
        serde_json::to_vec(&json!({
            "apiVersion":"v1","kind":"Config",
            "clusters":[{"name":"test","cluster":{"server":"https://127.0.0.1:9"}}],
            "users":[{"name":"test","user":{"token":TOKEN}}],
            "contexts":[{"name":"test","context":{"cluster":"test","user":"test","namespace":"control"}}],
            "current-context":"test"
        }))?,
    )?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_aps"));
    command
        .args([
            "audit",
            "--domain",
            "example",
            "--transition",
            "tceirceircfardairceirceirce-1",
            "--cluster-binding",
            "cluster-a",
            "--namespace",
            "workload",
            "--control-namespace",
            "control",
        ])
        .env_clear()
        .env("KUBECONFIG", &kubeconfig);
    if let Some(database) = database {
        command.env("APSIDES_INVENTORY_DATABASE", database);
    }
    let output = command.output()?;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr)?;
    assert!(!error.contains(TOKEN));
    Ok(error)
}

#[test]
fn audit_does_not_create_a_missing_database() -> TestResult {
    let directory = tempfile::tempdir()?;
    let database = directory.path().join("missing.db");
    let error = audit(directory.path(), Some(&database))?;
    assert!(
        error.starts_with("aps: coordination backend operation failed:"),
        "{error}"
    );
    assert!(!database.exists());
    Ok(())
}

#[test]
fn audit_reads_the_cluster_when_no_database_is_configured() -> TestResult {
    let directory = tempfile::tempdir()?;
    let error = audit(directory.path(), None)?;
    assert!(!error.contains("APSIDES_INVENTORY_DATABASE"), "{error}");
    assert!(!error.contains("coordination backend"), "{error}");
    Ok(())
}
