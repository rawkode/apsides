//! Join current discovery evidence to a witnessed delivery snapshot.
//! This path never obtains a credential, issues a ticket or advances a clock.
use super::{Catalog, Inputs, Platform, Resolution, Result, Snapshots, document, now};
use crate::cli::fleet::Store;
use compiler_core::digest;
use fleet::{
    profile::Snapshot,
    waves::{Destination, Diagnosis, Journal, Policy},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn compare(plan: &Resolution, delivery: &Diagnosis) -> Result<Value> {
    let mut targets = BTreeMap::new();
    for (id, resolved) in &plan.targets {
        let input = &resolved.input;
        let full = digest(resolved)?;
        let drift = delivery.targets.get(id).map_or_else(
            || vec!["unreviewed"],
            |before| {
                let mut changes = Vec::new();
                if before.reviewed_candidate != resolved.candidate_digest {
                    changes.push("candidate");
                }
                if before.reviewed_enrollment != resolved.enrollment_digest {
                    changes.push("enrollment");
                }
                if before.reviewed_input != resolved.input_digest {
                    changes.push("input");
                }
                if changes.is_empty() && before.reviewed_target != full {
                    changes.push("review-context");
                }
                changes
            },
        );
        targets.insert(
            id,
            json!({
                "changes":drift, "stage":resolved.stage, "destination":Destination::from(resolved),
                "hostname":input.hostname, "ingressClass":input.ingress_class,
                "tlsProfile":input.tls_profile, "replicas":input.replicas,
                "replicaOrigin":resolved.replica_origin, "replicaSources":resolved.replica_sources,
                "inputDigest":resolved.input_digest, "candidateDigest":resolved.candidate_digest,
                "requires":resolved.requires,
            }),
        );
    }
    let retired: Vec<_> = delivery
        .targets
        .iter()
        .filter_map(|(id, reviewed)| {
            plan.targets
                .get(id)
                .is_none_or(|t| {
                    t.stage != reviewed.stage
                        || Destination::from(t) != reviewed.reviewed_destination
                })
                .then_some(id)
        })
        .collect();
    let current = digest(plan)?;
    let state = match &delivery.plan_digest {
        None => "unreviewed",
        Some(reviewed) if reviewed == &current => "matched",
        Some(_) => "changed",
    };
    Ok(
        json!({"state":state, "planDigest":current, "targets":targets, "retirementReviewRequired":retired}),
    )
}

pub(super) fn inspect(inputs: &Inputs, store: &Store) -> Result<Value> {
    let policy: Policy = document(&store.policy, "delivery policy")?;
    let platform: Platform = document(&inputs.platform, "platform")?;
    let catalog: Catalog = document(&inputs.catalog, "catalog")?;
    let mut snapshots = Snapshots::new();
    // Never derive a path from an unvalidated cluster name. A missing or
    // malformed peer still permits an explanation of the recorded rollout.
    if platform.validate(now()?).is_ok() {
        for name in platform.clusters.keys() {
            let path = inputs.snapshots.join(format!("{name}.json"));
            if let Ok(signed) = document(&path, "signed cluster snapshot") {
                snapshots.insert(name.clone(), signed);
            }
        }
    }
    let delivery = Journal::diagnose(&store.database, &policy)?;
    let at = delivery.as_of;
    let mut clusters = BTreeMap::new();
    let valid = platform.validate(at).is_ok();
    if valid {
        for (id, cluster) in &platform.clusters {
            let result = snapshots.get(id).map_or_else(
                || json!({"state":"unavailable", "reason":"missing or malformed cluster snapshot"}),
                |signed| match Snapshot::telemetry(signed, id, cluster, at) {
                    Ok(sample) => json!({"state":"current","sample":sample}),
                    Err(err) => json!({"state":"rejected","reason":err.to_string()}),
                },
            );
            clusters.insert(id, result);
        }
    }
    let plan = match catalog.resolve(&platform, &snapshots, at) {
        Ok(plan) => compare(&plan, &delivery)?,
        Err(err) => json!({"state":"unresolved","reason":err.to_string()}),
    };
    let output = json!({
        "schemaVersion":"apsides.dev/fleet-diagnosis/v1", "diagnosticOnly":true,
        "delivery":delivery, "clusters":clusters, "plan":plan,
        "platformValid":valid,
        "enrollmentMatchesPolicy":valid && policy.check_custody(&platform).is_ok(),
    });
    let end = now()?;
    if end < at || end >= delivery.checkpoint_expires_at {
        return Err("delivery checkpoint expired during profile diagnosis".into());
    }
    Ok(output)
}
