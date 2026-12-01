//! The generated controller's real entrypoint: validates the embedded IR
//! and handler bundles, reads the startup configuration named by
//! [`crate::CONFIG_PATH_ENV`], and runs the selected mode on a
//! multi-threaded tokio runtime.

use std::env;
use std::path::Path;

use compiler_core::parse_and_validate;

use crate::{CONFIG_PATH_ENV, RuntimeError, read_startup, run, verify_embedded_handlers};

/// The generated controller's `fn main` calls this directly.
///
/// # Errors
///
/// Returns an error for invalid IR or startup configuration, embedded
/// handler bundles that do not match the IR, a missing or oversized
/// required file, or a Kubernetes operation failure.
pub fn start(
    ir_json: &'static str,
    handlers: &'static [(&'static str, &'static str)],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let plan = parse_and_validate(ir_json)?;
    verify_embedded_handlers(&plan, handlers)?;

    let path = env::var(CONFIG_PATH_ENV)
        .map_err(|_| RuntimeError::Configuration(format!("{CONFIG_PATH_ENV} is required")))?;
    let startup = read_startup(Path::new(&path))?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| {
            RuntimeError::Configuration(format!("failed to build the tokio runtime: {error}"))
        })?;
    rt.block_on(run(&plan, startup, handlers))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::StartupConfig;

    type TestResult<T = ()> = std::result::Result<T, String>;

    fn fixture_document() -> serde_json::Value {
        serde_json::json!({
            "mode": "fixture",
            "acknowledgement": "disposable-cluster-only",
            "irDigest": "sha256:unused",
            "clusterBinding": "fixture",
            "kubeconfig": "/tmp/kubeconfig",
            "context": "kind-fixture",
            "pollIntervalMillis": 100,
            "maxWatchCycles": 1,
        })
    }

    fn production_document() -> serde_json::Value {
        serde_json::json!({
            "mode": "production",
            "irDigest": format!("sha256:{}", "2".repeat(64)),
            "pollIntervalMillis": 5000,
            "baseBackoffMillis": 500,
            "maxBackoffMillis": 30000,
            "minMutationIntervalMillis": 100,
            "diagnosticsBind": "0.0.0.0:8080",
        })
    }

    #[test]
    fn fixture_config_parses_and_rejects_unknown_fields() -> TestResult {
        let StartupConfig::Fixture(config) =
            serde_json::from_value::<StartupConfig>(fixture_document())
                .map_err(|error| format!("valid fixture config: {error}"))?
        else {
            return Err("expected fixture mode".into());
        };
        assert_eq!(config.context, "kind-fixture");

        let mut unknown = fixture_document();
        unknown["unexpected"] = serde_json::Value::Bool(true);
        assert!(serde_json::from_value::<StartupConfig>(unknown).is_err());
        Ok(())
    }

    #[test]
    fn production_config_parses_and_rejects_unknown_fields() -> TestResult {
        let StartupConfig::Production(config) =
            serde_json::from_value::<StartupConfig>(production_document())
                .map_err(|error| format!("valid production config: {error}"))?
        else {
            return Err("expected production mode".into());
        };
        assert_eq!(config.poll_interval_millis, 5000);
        assert_eq!(config.diagnostics_bind.port(), 8080);

        let mut unknown = production_document();
        unknown["unexpected"] = serde_json::Value::Bool(true);
        assert!(serde_json::from_value::<StartupConfig>(unknown).is_err());
        Ok(())
    }
}
