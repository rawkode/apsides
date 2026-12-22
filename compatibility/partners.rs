//! The existing acceptance driver owns creation, signed release deployment,
//! redaction and teardown. Each test gets a different disposable cluster.
use acceptance::{
    Error, Result, aps, ensure,
    pair::{Candidate, policy},
    scenario::{self, Scenario},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};
use tokio::{process::Command, time::timeout};

// Check the configuration experiment independently of the partner's
// success flag. A Ready Pod alone says nothing about its loaded values.
fn verified_configuration(value: &Value) -> bool {
    let fresh = |samples: &Value, count| {
        samples.as_array().is_some_and(|seq| {
            seq.len() == count
                && seq.windows(2).all(|pair| {
                    matches!((pair[0].as_u64(), pair[1].as_u64()), (Some(a), Some(b)) if 0 < a && a < b)
                })
        })
    };
    let delivery = &value["B7"];
    let recovery = &value["B8"];
    let mut identities = BTreeSet::new();
    for key in [
        &delivery["reader"],
        &delivery["replacement"],
        &delivery["settings"],
        &recovery["original"],
        &recovery["recovered"],
        &recovery["rollback"],
        &recovery["candidate"],
    ] {
        let Some(uid) = key.as_str() else {
            return false;
        };
        if uid.len() != 36
            || !uid.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_hexdigit() && !b.is_ascii_uppercase(),
            })
            || uid == "00000000-0000-0000-0000-000000000000"
            || !identities.insert(uid)
        {
            return false;
        }
    }
    delivery["order"] == json!(["environment", "volume", "subPath"])
        && delivery["observed"] == json!(["AAA", "ABA", "BBB"])
        && delivery["restarts"] == 0
        && recovery["observed"] == json!(["AAA", "AAA", "AAA", "AAA"])
        && recovery["exitCode"] == 7
        && fresh(&delivery["samePodSamples"], 2)
        && fresh(&recovery["samePodSamples"], 3)
}

#[test]
fn configuration_requires_fresh_reports_from_the_original_and_recreated_pods() {
    let uid = |i: u8| format!("ccff2211-6ab3-4dd9-a51c-950c3e8603d{i}");
    let report = json!({
        "B7": {
            "reader": uid(1), "replacement": uid(2), "settings": uid(3),
            "order": ["environment", "volume", "subPath"], "restarts": 0,
            "observed": ["AAA", "ABA", "BBB"], "samePodSamples": [1, 50]
        },
        "B8": {
            "original": uid(4), "recovered": uid(5), "candidate": uid(6), "rollback": uid(7),
            "observed": ["AAA", "AAA", "AAA", "AAA"], "samePodSamples": [3, 69, 70], "exitCode": 7
        },
    });
    assert!(verified_configuration(&report));
    for (case, field, changed) in [
        ("B7", "observed", json!(["AAA", "AAA", "BBB"])),
        ("B7", "samePodSamples", json!([41, 41])),
        ("B7", "restarts", json!(false)),
        ("B8", "samePodSamples", json!([3, 70])),
        ("B8", "samePodSamples", json!([3, 70, 70])),
        ("B8", "samePodSamples", json!([3, 70, 69])),
        ("B8", "samePodSamples", json!([3, 2, 70])),
        ("B8", "samePodSamples", json!([3, true, 70])),
        ("B8", "observed", json!(["AAA", "AAA", "AAA"])),
        ("B8", "rollback", json!(uid(3))),
        ("B8", "recovered", json!(uid(4))),
        ("B8", "candidate", Value::Null),
        ("B8", "exitCode", json!(137)),
    ] {
        let mut inconsistent = report.clone();
        inconsistent[case][field] = changed;
        assert!(!verified_configuration(&inconsistent));
    }
}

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
            && evidence["passed"] == true
            && verified_configuration(&evidence["config"]),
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
