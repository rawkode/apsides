//! `aps deploy` — build a program's controller if needed and run it, with its
//! RBAC, in the cluster the current kubeconfig context selects.
//!
//! The steps are: compile; build the controller image unless the previous
//! build in the deploy directory had the same inputs ([`build`]); deliver the
//! image to a kind cluster's nodes or push it to `--image` ([`image`]);
//! check the server ([`compatibility`]); server-side apply the objects
//! [`render`] produces, create the rollout key if needed, prune stale RBAC and
//! wait for the controller to roll out ([`cluster`]).

mod build;
mod cluster;
mod compatibility;
mod image;
mod render;

use crate::{Result, cli, report};
use serde_json::{Value, json};

/// # Errors
/// Returns an error if the program does not compile or build, the image
/// cannot reach the cluster, the cluster is too old or lacks a required API,
/// any object is rejected, or the controller does not become ready.
pub fn command(arguments: &cli::Deploy) -> Result<()> {
    let built = build::prepare(arguments)?;
    let plan = &built.plan;
    let domain = plan.ir.domain.id.as_str();
    let context = cluster::current_context()?;

    if arguments.dry_run {
        // Without a cluster to deliver to, the image is shown under the
        // repository a kind cluster would receive it as.
        let transport = match &arguments.image {
            Some(_) => image::Transport::choose(context.as_deref(), arguments.image.as_deref())?,
            None => image::Transport::Kind {
                cluster: String::new(),
            },
        };
        let repository = transport.repository(domain);
        let objects = render::objects(plan, &format!("{repository}@{}", built.image_digest))?;
        let mut list = render::list(&objects);
        if let Some(secret) = rollout_key_identity(plan) {
            list["createdIfAbsent"] = json!([secret]);
        }
        return report::emit(&list);
    }

    let transport = image::Transport::choose(context.as_deref(), arguments.image.as_deref())?;
    let runtime = tokio::runtime::Runtime::new()?;
    let client = runtime.block_on(cluster::connect())?;
    let server_version = runtime.block_on(compatibility::compatibility(&client, plan))?;
    let image = image::deliver(
        &transport,
        domain,
        &built.archive,
        &built.image_digest,
        &built.platform,
    )?;
    let objects = render::objects(plan, &image)?;
    let applied = runtime.block_on(cluster::apply(&client, plan, &objects))?;
    runtime.block_on(cluster::wait_for_rollout(&client, plan))?;
    report::emit(&json!({
        "status": "deployed",
        "context": context,
        "serverVersion": server_version,
        "domain": domain,
        "controlNamespace": plan.ir.domain.control_namespace,
        "irDigest": plan.ir_digest,
        "image": image,
        "imageTransport": transport.name(),
        "build": if built.reused { "reused" } else { "built" },
        "applied": applied.objects,
        "pruned": applied.pruned,
        "rolloutKey": applied.rollout_key,
    }))
}

/// The rollout key `Secret` a deploy creates when absent, without its data.
fn rollout_key_identity(plan: &compiler_core::CompiledPlan) -> Option<Value> {
    render::needs_rollout_key(plan).then(|| {
        json!({"kind": "Secret", "namespace": plan.ir.domain.control_namespace,
            "name": render::rollout_key_name(plan)})
    })
}
