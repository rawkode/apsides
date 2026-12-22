//! The bounded `ConfigMap` graph supported by the fleet admission webhook.
use crate::{Result, require};
use compiler_core::{InputMode, Ir, PROFILE_NAME};
use std::collections::BTreeSet;

const MAX_READS: usize = 8;

/// Named inputs needed to verify a specific mutation. Include the input
/// snapshots behind a handler output used for a rollout.
#[must_use]
pub fn dependencies<'a>(ir: &'a Ir, resource: &str) -> BTreeSet<&'a str> {
    let mut reads: BTreeSet<_> = ir
        .reactions
        .iter()
        .filter(|reaction| reaction.target == resource)
        .flat_map(|reaction| reaction.inputs.iter().map(String::as_str))
        .collect();
    for handler in &ir.handlers {
        if handler
            .outputs
            .iter()
            .any(|id| id == resource || reads.contains(id.as_str()))
        {
            reads.extend(handler.inputs.iter().map(String::as_str));
        }
    }
    reads
}

pub(crate) fn validate(ir: &Ir) -> Result<()> {
    // The Kubernetes root CA publisher owns this name independently.
    require(
        !ir.resources
            .iter()
            .any(|r| r.kind == "ConfigMap" && r.name == "kube-root-ca.crt")
            && !ir
                .inputs
                .iter()
                .any(|i| i.kind == "ConfigMap" && i.name == "kube-root-ca.crt"),
        "kube-root-ca.crt is reserved for the Kubernetes root CA publisher",
    )?;
    // Inputs from publishers have independently enrolled UIDs. The only
    // second hop in this profile is output -> Deployment revision.
    require(
        ir.handlers.iter().flat_map(|h| &h.inputs).all(|id| {
            ir.inputs.iter().any(|i| {
                i.id == *id
                    && i.mode == InputMode::Observed
                    && i.kind == "ConfigMap"
                    && !i.sensitive
                    && i.name != PROFILE_NAME
            })
        }),
        "fleet handlers require directly observed non-sensitive ConfigMaps",
    )?;
    require(
        ir.outputs
            .iter()
            .all(|output| ir.handlers.iter().any(|h| h.outputs.contains(&output.id))),
        "unbound handler output in fleet plan",
    )?;
    for resource in &ir.resources {
        let reads = dependencies(ir, &resource.id);
        require(
            reads.len() <= MAX_READS
                && reads.iter().all(|id| {
                    ir.inputs.iter().any(|input| {
                        input.id == *id
                            && input.name != PROFILE_NAME
                            && input.kind == "ConfigMap"
                            && !input.sensitive
                            && input.mode != InputMode::Managed
                    })
                }),
            "fleet revision requires at most eight observed ConfigMaps or handler outputs",
        )?;
    }
    Ok(())
}
