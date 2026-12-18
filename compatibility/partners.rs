//! The existing acceptance driver owns creation, signed release deployment,
//! redaction and teardown. Each test gets a different disposable cluster.
use acceptance::{
    Error, Result, aps, ensure,
    pair::{Candidate, policy},
    scenario::{self, Scenario},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, time::Duration};
use tokio::{process::Command, time::timeout};

async fn exercise(scenario: &mut Scenario<'_>, partner: &str, profile: &str) -> Result {
    let candidate = Candidate::read(&scenario.inputs.handler_output_release)?;
    let policies = BTreeMap::from([("handler-output".to_owned(), policy(&candidate.plan))]);
    let platform = scenario.prepare(&[&candidate], &policies).await?;
    scenario
        .objects
        .create(&json!({
            "apiVersion":"v1", "kind":"ConfigMap",
            "metadata":{"name":"handler-source","namespace":"default"},
            "data":{"profile":profile, "replicas":"1"}
        }))
        .await?;
    let run = scenario
        .deploy(&platform, &candidate.root, "handler-output")
        .await?;
    aps::committed(
        &run,
        &candidate.release_digest,
        &candidate.manifest.ir_digest,
    )?;

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let config = scenario.cluster.directory().join("partner.kubeconfig");
    scenario.cluster.export_kubeconfig(&config)?;
    let mut driver = Command::new("python3");
    driver
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .arg("-E")
        .arg(root.join("compatibility/live.py"))
        .arg("--cache")
        .arg(root.join("work/compatibility/cache"))
        .arg("--kubeconfig")
        .arg(config)
        .arg("--cluster")
        .arg(scenario.cluster.name())
        .arg("--partner")
        .arg(partner)
        .arg("--profile")
        .arg(profile)
        .kill_on_drop(true);
    let output = timeout(Duration::from_mins(30), driver.output())
        .await
        .map_err(|_| Error::Deadline("partner integration".to_owned()))??;
    // Only a structured allowlisted summary is publishable. Never copy
    // controller, kubectl or application stderr to acceptance diagnostics.
    let evidence: Value = serde_json::from_slice(&output.stdout)?;
    scenario.recorder.document("partner.json", output.stdout);
    ensure(
        output.status.success()
            && evidence["partner"] == partner
            && evidence["profile"] == profile
            && evidence["passed"] == true,
        "partner reconciliation failed, see partner.json",
    )?;
    scenario.recorder.check("partner-reconciliation", &evidence);
    Ok(())
}

macro_rules! partner {
    ($name:ident, $partner:literal, $profile:literal) => {
        #[tokio::test]
        #[ignore = "creates kind cluster; requires signed acceptance inputs and compatibility/fetch.py --live"]
        async fn $name() -> Result {
            scenario::run(&stringify!($name).replace('_', "-"), async |scenario| {
                exercise(scenario, $partner, $profile).await
            })
            .await
        }
    };
}

partner!(argo_eu, "argo", "stg-eu");
partner!(argo_us, "argo", "stg-us");
partner!(flux_eu, "flux", "stg-eu");
partner!(flux_us, "flux", "stg-us");
