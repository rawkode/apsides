//! Static GitOps interchange. Keep the controller's validation and never discard
//! behavior that would require the runtime to stay active.

use super::{compile, init};
use crate::{Result, artifact, bun, cli, report};
use compiler_core::{CompiledPlan, InputMode};
use serde_json::{Value, json};
use std::{
    io::{self, BufWriter, Read as _, Write as _},
    path::Path,
    process::Stdio,
};

const LIMIT: u64 = 8 * 1024 * 1024;

fn read(path: &Path) -> Result<String> {
    Ok(String::from_utf8(packaging::fs::read_regular(
        path, LIMIT,
    )?)?)
}

fn driver(mode: &str, directory: Option<&Path>, input: &impl serde::Serialize) -> Result<()> {
    let mut command = bun::script("manifests.ts")?;
    command.arg(mode);
    if let Some(path) = directory {
        command.arg(path);
    }
    let mut child = command.stdin(Stdio::piped()).spawn()?;
    let write = (|| -> Result<()> {
        let mut pipe = BufWriter::new(child.stdin.take().ok_or("missing manifest pipe")?);
        serde_json::to_writer(&mut pipe, input)?;
        Ok(pipe.flush()?)
    })();
    if !child.wait()?.success() {
        return Err("manifest processing failed".into());
    }
    write
}

fn same_objects(expected: &[Value], plan: &CompiledPlan) -> bool {
    // Compiler validation enforces unique Kubernetes identities. Its canonical
    // resource order may differ from a chart's original document order.
    expected.len() == plan.ir.resources.len()
        && plan
            .ir
            .resources
            .iter()
            .all(|r| expected.contains(&r.desired))
}

/// # Errors
/// Fails before publishing if the source does not reproduce the input objects.
pub fn import(arguments: &cli::Import) -> Result<()> {
    let directory = init::destination(&arguments.directory)?;
    let manifests = if arguments.file == Path::new("-") {
        let mut data = String::new();
        io::stdin().take(LIMIT + 1).read_to_string(&mut data)?;
        if data.len() as u64 > LIMIT {
            return Err("manifest input exceeds 8 MiB".into());
        }
        data
    } else {
        read(&arguments.file)?
    };
    let discovery = arguments.api_resources.as_deref().map(read).transpose()?;
    let input = json!({
        "manifests": manifests, "discovery": discovery,
        "domain": {
            "id": arguments.id, "namespace": arguments.namespace, "controlNamespace": arguments.control_namespace,
            "clusterBinding": arguments.cluster_binding, "policyRef": arguments.policy_ref
        }
    });
    let plan = init::create(&directory, |stage| {
        driver("import", Some(stage), &input)?;
        let validated = compile::plan(&stage.join("program.tsx"), false)?;
        let desired: Vec<Value> = serde_json::from_str(&read(&stage.join("desired.json"))?)?;
        if !same_objects(&desired, &validated) {
            return Err("import changed the desired objects, refusing to publish".into());
        }
        Ok(validated)
    })?;
    report::emit(&json!({
        "status": "imported", "directory": directory, "entry": "program.tsx",
        "resources": plan.ir.resources.len(), "irDigest": plan.ir_digest,
        "sourceLock": "apsides.lock.json", "productionReady": false
    }))
}

fn static_objects(plan: &CompiledPlan) -> Result<Vec<&Value>> {
    let ir = &plan.ir;
    if ir.test_only {
        return Err("cannot render synthetic fixture objects".into());
    }
    if !ir.handlers.is_empty()
        || !ir.reactions.is_empty()
        || !ir.outputs.is_empty()
        || ir
            .inputs
            .iter()
            .any(|input| input.mode != InputMode::Managed)
    {
        return Err("static manifests cannot implement observations, handlers or rollouts. Use aps build for this program".into());
    }
    if ir
        .resources
        .iter()
        .any(|r| r.force || r.lifecycle.deletion_policy == compiler_core::DeletionPolicy::Delete)
    {
        return Err(
            "static manifests cannot carry controller ownership takeover or deletion policies"
                .into(),
        );
    }
    let mut resources = ir.resources.iter().collect::<Vec<_>>();
    // Make prerequisites available first. The GitOps owner still has to wait
    // for admission, CRD establishment and readiness between dependent stages.
    resources.sort_by_key(|r| match (r.api_version.as_str(), r.kind.as_str()) {
        ("v1", "Namespace") => 0,
        ("apiextensions.k8s.io/v1", "CustomResourceDefinition") => 1,
        _ => 2,
    });
    Ok(resources.into_iter().map(|r| &r.desired).collect())
}

/// # Errors
/// Rejects invalid sources, tampered artifacts and controller-only behavior.
pub fn render(arguments: &cli::Render) -> Result<()> {
    let plan = match &arguments.artifact {
        Some(path) => artifact::verified_plan(path)?.0,
        None => compile::plan(
            arguments
                .source
                .as_deref()
                .unwrap_or(Path::new("program.tsx")),
            false,
        )?,
    };
    let items = static_objects(&plan)?;
    match arguments.format {
        cli::RenderFormat::Json => {
            report::emit(&json!({"apiVersion":"v1", "kind":"List", "items":items}))
        }
        cli::RenderFormat::Yaml => driver("yaml", None, &items),
    }
}
