//! Static `GitOps` interchange. Keep the controller's validation and never discard
//! behavior that would require the runtime to stay active.

use super::{check, compile, init};
use crate::{Result, artifact, bun, cli, report};
use compiler_core::{CompiledPlan, InputMode};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read as _},
    path::Path,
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
    if mode == "yaml" {
        command.stdout(std::process::Stdio::inherit());
    }
    if let Some(path) = directory {
        command.arg(path);
    }
    if !bun::with_json(&mut command, input)?.success() {
        return Err("manifest processing failed".into());
    }
    Ok(())
}

struct Imported {
    plan: CompiledPlan,
    changes: Vec<Value>,
    text: String,
    discovery_digest: Option<String>,
    indices: std::collections::BTreeMap<String, usize>,
}

/// # Errors
/// Requires a locked project and its matching definitions. An existing SDK
/// must already match. Never delete local edits or overwrite other modules.
pub fn prepare(arguments: &cli::Prepare) -> Result<()> {
    let directory = init::destination(&arguments.directory)?;
    let lock = read(&directory.join("apsides.lock.json"))?;
    let discovery = arguments.api_resources.as_deref().map(read).transpose()?;
    let stage = tempfile::tempdir_in(&directory)?;
    init::write_sdk(stage.path())?;
    driver(
        "prepare",
        Some(stage.path()),
        &json!({ "lock": lock, "discovery": discovery }),
    )?;
    let generated = stage.path().join(".aps");
    let destination = directory.join(".aps");
    let files = packaging::fs::file_manifest(&generated)?;
    match fs::symlink_metadata(&destination) {
        Ok(metadata) if metadata.is_dir() => {
            let current = packaging::fs::file_manifest(&destination)?;
            if files
                .iter()
                .any(|(path, digest)| current.get(path) != Some(digest))
            {
                return Err(
                    "generated files differ. Move the existing .aps directory aside and retry"
                        .into(),
                );
            }
        }
        Ok(_) => return Err("expected .aps to be a real directory".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::rename(generated, destination)?,
        Err(e) => return Err(e.into()),
    }
    report::emit(&json!({
        "status": "prepared", "directory": directory,
        "generatedModules": files.len(),
    }))
}

fn import_project(arguments: &cli::Import, directory: &Path) -> Result<Imported> {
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
    let mut input = json!({
        "manifests": manifests, "discovery": discovery, "normalize": arguments.normalize,
        "domain": {
            "id": arguments.id, "namespace": arguments.namespace, "controlNamespace": arguments.control_namespace,
            "clusterBinding": arguments.cluster_binding, "policyRef": arguments.policy_ref
        }
    });
    if let Some(path) = &arguments.parameters {
        let parameters = compiler_core::parse_strict(&read(path)?)?;
        if !parameters.is_object() {
            return Err("expected an object mapping parameter names to fields".into());
        }
        input["parameters"] = parameters;
    }
    init::create(directory, |stage| {
        driver("import", Some(stage), &input)?;
        let validated = compile::plan(&stage.join("program.tsx"), arguments.diagnostics)?;
        let desired: Vec<Value> = serde_json::from_str(&read(&stage.join("desired.json"))?)?;
        let changes: Vec<Value> = serde_json::from_str(&read(&stage.join("normalizations.json"))?)?;
        if !arguments.normalize && !changes.is_empty() {
            return Err("unexpected import normalizations".into());
        }
        // The compiler enforces unique identities but may reorder a chart.
        // Bind each compiled ID to its original input object by full equality.
        let mismatch = "import changed the desired objects, refusing to publish";
        if desired.len() != validated.ir.resources.len() {
            return Err(mismatch.into());
        }
        let mut indices = std::collections::BTreeMap::new();
        for resource in &validated.ir.resources {
            let index = desired
                .iter()
                .position(|item| item == &resource.desired)
                .ok_or(mismatch)?;
            indices.insert(resource.id.clone(), index);
        }
        Ok(Imported {
            plan: validated,
            changes,
            text: manifests,
            indices,
            discovery_digest: discovery.map(|text| packaging::digest::digest(text.as_bytes())),
        })
    })
}

/// # Errors
/// Fails before publishing if the source does not reproduce the input objects.
pub fn import(arguments: &cli::Import) -> Result<()> {
    let directory = init::destination(&arguments.directory)?;
    let Imported { plan, changes, .. } = import_project(arguments, &directory)?;
    let mut receipt = json!({
        "status": "imported", "directory": directory, "entry": "program.tsx",
        "resources": plan.ir.resources.len(), "irDigest": plan.ir_digest, "normalizations": changes,
        "sourceLock": "apsides.lock.json", "productionReady": false
    });
    if arguments.parameters.is_some() {
        receipt["values"] = json!("release.values.json");
    }
    report::emit(&receipt)
}

/// Validate the same inventory as import, with no persistent source tree.
pub(super) fn lint(file: &Path, options: &cli::Lint) -> Result<(Value, bool)> {
    let temp = tempfile::tempdir()?;
    let request = cli::Import {
        file: file.to_owned(),
        directory: temp.path().join("review"),
        api_resources: options.api_resources.clone(),
        parameters: None,
        normalize: options.normalize,
        diagnostics: options.policy.diagnostics,
        id: cli::IMPORT_ID.into(),
        namespace: options.namespace.clone(),
        control_namespace: cli::IMPORT_CONTROL.into(),
        cluster_binding: cli::IMPORT_BINDING.into(),
        policy_ref: cli::IMPORT_POLICY.into(),
    };
    let result = import_project(&request, &request.directory)?;
    let file = if file == Path::new("-") {
        Path::new("<stdin>")
    } else {
        file
    };
    let source = json!({"text": result.text, "indices": result.indices, "file": file});
    let (mut report, denied) = check::evaluate_at(&result.plan, &options.policy, Some(&source))?;
    report["manifest"] = json!({
        "digest": packaging::digest::digest(result.text.as_bytes()),
        "apiResourcesDigest": result.discovery_digest, "namespace": options.namespace,
        "normalizations": result.changes
    });
    Ok((report, denied))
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

/// A release job may update public values in an already reviewed program.
/// Compare the entire verified plan before publishing, including fields
/// that are intentionally redacted in the human-readable desired diff.
fn promotion(base: &Path, parameters: &Path, head: &CompiledPlan) -> Result<Value> {
    let (mut prior, _) = artifact::verified_plan(base)?;
    let _ = static_objects(&prior)?;
    let text = read(parameters)?;
    let selectors = compiler_core::parse_strict(&text)?;
    let denied = "promotion must preserve the reviewed program, resources and permissions";
    let mut values = false;
    let mut changed_values = false;
    for (old, new) in prior
        .ir
        .provenance
        .inputs
        .iter_mut()
        .zip(&head.ir.provenance.inputs)
    {
        if old.path.ends_with(".values.json") {
            values = true;
            changed_values |= old.sha256 != new.sha256;
            old.sha256.clone_from(&new.sha256);
        }
    }
    if !values {
        return Err("promotion requires locked values in the reviewed program".into());
    }
    if !changed_values && prior.ir_digest != head.ir_digest {
        return Err("promotion changed the plan without changing locked values".into());
    }
    if head
        .indirect_risks
        .iter()
        .any(|risk| !prior.indirect_risks.contains(risk))
    {
        return Err("promotion cannot add indirect risks".into());
    }
    let mut before = Vec::new();
    let mut after = Vec::new();
    for (old, new) in prior.ir.resources.iter_mut().zip(&head.ir.resources) {
        before.push(std::mem::replace(&mut old.desired, new.desired.clone()));
        after.push(&new.desired);
    }
    // Check all remaining fields, including the resource IDs, non-data
    // provenance, lifecycle, API mappings, effects and request plan.
    let digest = std::mem::replace(&mut prior.ir_digest, head.ir_digest.clone());
    prior.indirect_risks.clone_from(&head.indirect_risks);
    if prior != *head {
        return Err(denied.into());
    }
    driver(
        "promotion",
        None,
        &json!({
            "base": before, "head": after, "parameters": selectors,
        }),
    )?;
    Ok(json!({
        "baseIrDigest": digest, "parametersDigest": packaging::digest::digest(text.as_bytes()),
    }))
}

/// Keep the receipt, source files and controller credentials out of the
/// directory that the reconciler packages. Publish only a complete tree.
fn render_root(
    directory: &Path,
    items: &[&Value],
    plan: &CompiledPlan,
    policy: Option<Value>,
    comparison: Option<Value>,
) -> Result<()> {
    if items.is_empty() {
        return Err("refusing to publish an empty Kustomize root".into());
    }
    let destination = std::path::absolute(directory)?;
    match fs::symlink_metadata(&destination) {
        Ok(_) => return Err("render requires a new directory".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let parent = destination.parent().ok_or("expected an output directory")?;
    let stage = tempfile::Builder::new()
        .prefix(".aps-render-")
        .tempdir_in(parent)?;
    let output = fs::File::create_new(stage.path().join("resources.yaml"))?;
    let mut command = bun::script("manifests.ts")?;
    command.arg("yaml").stdout(output);
    if !bun::with_json(&mut command, &items)?.success() {
        return Err("manifest processing failed".into());
    }
    fs::write(
        stage.path().join("kustomization.yaml"),
        "apiVersion: kustomize.config.k8s.io/v1beta1\nkind: Kustomization\nresources:\n  - resources.yaml\n",
    )?;
    let files = packaging::fs::file_manifest(stage.path())?;
    fs::rename(stage.path(), &destination)?;
    let mut receipt = json!({
        "status": "rendered", "directory": directory, "resources": items.len(),
        "irDigest": plan.ir_digest, "files": files
    });
    if let Some(policy) = policy {
        receipt["policy"] = policy;
    }
    if let Some(comparison) = comparison {
        receipt["promotion"] = comparison;
    }
    report::emit(&receipt)
}

/// # Errors
/// Rejects invalid sources, tampered artifacts, mismatched review digests,
/// failed policies and controller-only behavior before writing manifests.
pub fn render(arguments: &cli::Render) -> Result<()> {
    let options = &arguments.policy;
    let plan = check::load_plan(
        arguments.source.as_deref(),
        arguments.artifact.as_deref(),
        options.diagnostics,
    )?;
    if arguments
        .expect_ir_digest
        .as_ref()
        .is_some_and(|expected| *expected != plan.ir_digest)
    {
        return Err("rendered plan does not match the expected IR digest".into());
    }
    let items = static_objects(&plan)?;
    let comparison = match (&arguments.base, &arguments.parameters) {
        (None, None) => None,
        (Some(base), Some(parameters)) => Some(promotion(base, parameters, &plan)?),
        _ => return Err("promotion requires both --base and --parameters".into()),
    };
    let policy = if options.profile.is_some() || options.rules.is_some() {
        let (decision, denied) = check::evaluate(&plan, options)?;
        if denied {
            if options.diagnostics {
                report::note(&decision)?;
            }
            return Err(
                "render blocked by Kubernetes policy. Run aps lint with the same rules for details"
                    .into(),
            );
        }
        Some(decision)
    } else {
        None
    };
    if let Some(directory) = &arguments.directory {
        return render_root(directory, &items, &plan, policy, comparison);
    }
    match arguments.format {
        cli::RenderFormat::Json => {
            report::emit(&json!({"apiVersion":"v1", "kind":"List", "items":items}))
        }
        cli::RenderFormat::Yaml => driver("yaml", None, &items),
    }
}
