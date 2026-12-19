//! The public deploy path and the stock configuration of the shop example.
use acceptance::{
    Result, aps,
    pair::{Candidate, policy},
    reactive::{self, DOMAIN, Edit, NAMESPACE},
    scenario,
};
use serde_json::json;
use std::collections::BTreeMap;

#[tokio::test]
#[ignore = "creates a kind cluster and requires signed acceptance inputs"]
async fn shop_decisions_reach_every_replica_and_survive_restart() -> Result {
    scenario::run("reactive-shop", async |scenario| {
        let candidate = Candidate::read(&scenario.inputs.reactive_release)?;
        let plan = &candidate.plan;
        let objects = scenario.objects.clone();
        objects
            .create(&json!({
                "apiVersion":"v1","kind":"Namespace","metadata":{"name":NAMESPACE}
            }))
            .await?;
        let policies = BTreeMap::from([(DOMAIN.to_owned(), policy(plan))]);
        let platform = scenario.prepare(&[&candidate], &policies).await?;
        reactive::seed(&objects, plan).await?;
        let run = scenario
            .deploy(&platform, &candidate.root, "reactive-initial")
            .await?;
        aps::committed(
            &run,
            &candidate.release_digest,
            &candidate.manifest.ir_digest,
        )?;

        let initial = reactive::observe(&objects, plan, Edit::Initial).await?;
        scenario
            .recorder
            .check("twelve-decisions-and-two-serving-pods", &json!(initial));

        let equal = reactive::publish(&objects, plan, &initial, Edit::Equivalent).await?;
        reactive::unchanged(&objects, plan, Edit::Equivalent, &equal).await?;
        scenario
            .recorder
            .check("equivalent-edit-keeps-both-pods", &json!(equal));

        let changed = reactive::publish(&objects, plan, &equal, Edit::Changed).await?;
        scenario
            .recorder
            .check("effective-edit-replaces-both-pods-once", &json!(changed));

        let restart = crate::restart::controller(&objects, &platform, DOMAIN).await?;
        reactive::unchanged(&objects, plan, Edit::Changed, &changed).await?;
        restart.verify(&objects, &platform).await?;
        scenario.recorder.check(
            "restart-preserves-checkpoints-and-replicas",
            &json!({"writer":restart,"shop":changed}),
        );
        // Silence after a restart also fits a broken watch. Require a fresh
        // checkpoint for a new spelling while preserving the replacement Pods.
        let resumed = reactive::publish(&objects, plan, &changed, Edit::Reaffirmed).await?;
        reactive::unchanged(&objects, plan, Edit::Reaffirmed, &resumed).await?;
        restart.verify(&objects, &platform).await?;
        scenario.recorder.check(
            "replacement-processes-fresh-input-without-rollout",
            &json!({"writer":restart,"shop":resumed}),
        );
        Ok(())
    })
    .await
}
