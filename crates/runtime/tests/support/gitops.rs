//! A test-only client of the same exact-name LIST, conditional SSA,
//! ownership and no-op detection code as the native fixture controller.
//! The private control plane supplies its own inline loopback credentials.

use super::{
    FixtureRolloutKey, KubeRuntimeClient, RuntimeClient, install_rustls_provider, reconcile_once,
};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::io::Read;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    kubeconfig: serde_json::Value,
    ir: serde_json::Value,
    ir_digest: String,
    resources: Option<Vec<String>>,
}

#[tokio::test]
#[ignore = "invoked with the isolated control plane by compatibility/gitops_check.py"]
async fn apply() -> Result<(), Box<dyn std::error::Error>> {
    let mut message = Vec::new();
    std::io::stdin()
        .take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut message)?;
    if message.len() > 8 * 1024 * 1024 {
        return Err("oversize lab request".into());
    }
    let request: Request = serde_json::from_slice(&message)?;
    let plan = compiler_core::parse_and_validate(&serde_json::to_string(&request.ir)?)?;
    if plan.ir_digest != request.ir_digest
        || plan.ir.test_only
        || plan.ir.resources.iter().any(|resource| resource.force)
    {
        return Err("expected a verified release without forced writes".into());
    }

    install_rustls_provider()?;
    let client = KubeRuntimeClient::from_fixture_config_bytes(
        &serde_json::to_vec(&request.kubeconfig)?,
        "lab",
        plan.ir.domain.budgets.max_concurrent_requests,
        &plan.ir.domain.id,
    )
    .await?;
    let Some(ids) = request.resources else {
        let key = FixtureRolloutKey {
            key_id: "local-examples".into(),
            value: "synthetic-example-fixture-key-never-production".into(),
        };
        let report = reconcile_once(&plan, Some(&key), &client).await?;
        println!(
            "\nreconciled {} {}",
            plan.ir_digest,
            serde_json::to_string(&report)?
        );
        return Ok(());
    };
    if !plan.ir.reactions.is_empty() || !plan.ir.handlers.is_empty() || ids.is_empty() {
        return Err("only static inventories support ordered subsets".into());
    }
    let mut seen = BTreeSet::new();
    let resources = ids
        .iter()
        .map(|id| {
            plan.ir
                .resources
                .iter()
                .find(|resource| resource.id == *id && seen.insert(id))
                .ok_or("unknown or repeated lab resource")
        })
        .collect::<Result<Vec<_>, _>>()?;
    for resource in resources {
        client.apply_ssa(resource, &resource.desired).await?;
    }
    println!("\napplied {} resources at {}", seen.len(), plan.ir_digest);
    Ok(())
}
