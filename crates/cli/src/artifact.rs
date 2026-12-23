//! The compiled artifact: emission, its source record, and integrity checks.

pub mod input;

use crate::Result;
use compiler_core::{CompiledPlan, Handler, parse_and_validate};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path},
};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    schema_version: String,
    ir_digest: String,
    stage: String,
    production_ready: bool,
    files: BTreeMap<String, String>,
}

fn hash(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

fn controller_entry(plan: &CompiledPlan) -> String {
    format!(
        "//! Synchronous by design (see the Apsides v0.3 plan, \"5c. Filesystem\n\
         //! lockdown\"): `runtime::start` reads every file the controller will\n\
         //! ever need, builds the kube client's in-memory TLS/DNS state, then\n\
         //! applies a deny-all Landlock ruleset to this thread -- before any\n\
         //! other thread in the process exists -- and only then builds the\n\
         //! tokio runtime this generated binary never constructs itself. No\n\
         //! the usual tokio-main attribute macro here: that macro would build the runtime (and its\n\
         //! worker threads) before `main` runs at all, before lockdown had a\n\
         //! chance to happen first.\n\
         use std::io::Write as _;\n\n\
         const HANDLERS: &[(&str, &str)] = &[{handlers}];\n\n\
         fn main() {{\n    \
             if let Err(error) = runtime::start(include_str!(\"ir.json\"), HANDLERS) {{\n        \
                 let _ = writeln!(std::io::stderr().lock(), \"apsides controller: {{error}}\");\n        \
                 std::process::exit(1);\n    \
             }}\n\
         }}\n",
        handlers = handler_consts(&plan.ir.handlers),
    )
}

pub fn emit(plan: &CompiledPlan, output: &Path, stage: &Path) -> Result<()> {
    let assets = crate::assets::root()?;
    if output.exists() {
        return Err(
            "output already exists; use a fresh directory to avoid replacing an artifact".into(),
        );
    }
    fs::create_dir_all(output.join("controller/src"))?;
    let mut files = BTreeMap::new();
    embed_handlers(plan, output, stage, &mut files)?;
    for (name, value) in compiler_core::review_documents(plan) {
        write(
            output,
            name,
            &compiler_core::canonical_bytes(&value)?,
            &mut files,
        )?;
    }
    write(
        output,
        "ir.json",
        &serde_json::to_vec_pretty(&plan.ir)?,
        &mut files,
    )?;
    write(
        output,
        "plan.json",
        &serde_json::to_vec_pretty(plan)?,
        &mut files,
    )?;
    write(
        output,
        "test-plan.json",
        &serde_json::to_vec_pretty(&plan.test_plan)?,
        &mut files,
    )?;
    write(
        output,
        "controller/src/ir.json",
        &serde_json::to_vec_pretty(&plan.ir)?,
        &mut files,
    )?;
    files.extend(packaging::workspace::emit(&assets, output)?);
    write(
        output,
        "controller/Cargo.toml",
        packaging::workspace::CONTROLLER_MANIFEST.as_bytes(),
        &mut files,
    )?;
    let main_rs = controller_entry(plan);
    write(
        output,
        "controller/src/main.rs",
        main_rs.as_bytes(),
        &mut files,
    )?;
    let boundary = b"This is a local native compilation artifact. It is not a production OCI bundle.\nDeployment remains blocked until provenance, image identity, platform ceiling, claims, short-lived credentials, and generation transition gates pass.\nThe generated Rust embeds validated IR and the program's locked, bundled handler modules. Only the controller's embedded handler engine evaluates those bundles; the TSX program itself is never evaluated at runtime.\nCargo dependencies currently resolve from the prepared local cache. Cross-host reproducibility is not yet established.\n";
    write(output, "BOUNDARY.txt", boundary, &mut files)?;
    // The manifest is the completion marker. A failed offline resolution
    // or a missing compiler output must leave no verifiable artifact.
    prepare_lock(&assets, output, &mut files)?;
    record_source(output, stage, &mut files)?;
    let manifest = Manifest {
        schema_version: "apsides.dev/local-artifact/v1".into(),
        ir_digest: plan.ir_digest.clone(),
        stage: "compiled-source".into(),
        production_ready: false,
        files,
    };
    packaging::fs::write_new(
        &output.join("manifest.json"),
        &serde_json::to_vec_pretty(&manifest)?,
        0o644,
    )?;
    Ok(())
}

/// Rust source for `main.rs`'s `HANDLERS` static: one `(id, include_str!(...))`
/// tuple per declared handler, in IR order. `handler.id` is already a
/// validated DNS label (compiler-core's `dns_label`), so `{:?}` escaping is
/// defense in depth, not a requirement for correctness.
fn handler_consts(handlers: &[Handler]) -> String {
    handlers
        .iter()
        .map(|handler| {
            format!(
                "({:?}, include_str!({:?}))",
                handler.id,
                format!("handlers/{}.js", handler.id)
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Copy each declared handler's bundle (already written by the source
/// compiler at `stage/handlers/<id>.js`) into `controller/src/handlers/`
/// next to `ir.json`, so the generated `main.rs` can `include_str!` it,
/// after checking it matches the IR's own recorded `bundleSha256`.
fn embed_handlers(
    plan: &CompiledPlan,
    output: &Path,
    stage: &Path,
    files: &mut BTreeMap<String, String>,
) -> Result<()> {
    if plan.ir.handlers.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(output.join("controller/src/handlers"))?;
    for handler in &plan.ir.handlers {
        let bundle =
            fs::read(stage.join("handlers").join(format!("{}.js", handler.id))).map_err(|_| {
                format!(
                    "handler {} bundle is missing from the source stage",
                    handler.id
                )
            })?;
        if hash(&bundle) != format!("sha256:{}", handler.bundle_sha256) {
            return Err(format!(
                "handler {} bundle does not match its declared bundleSha256",
                handler.id
            )
            .into());
        }
        write(
            output,
            &format!("controller/src/handlers/{}.js", handler.id),
            &bundle,
            files,
        )?;
    }
    Ok(())
}

fn write(
    root: &Path,
    name: &str,
    bytes: &[u8],
    files: &mut BTreeMap<String, String>,
) -> Result<()> {
    fs::write(root.join(name), bytes)?;
    files.insert(name.into(), hash(bytes));
    Ok(())
}

fn record_source(root: &Path, stage: &Path, files: &mut BTreeMap<String, String>) -> Result<()> {
    fs::create_dir(root.join("source"))?;
    for name in [
        "program.mjs",
        "program.mjs.map",
        "evaluate.mjs",
        "source-map.json",
        "build-inputs.json",
        "fixtures.json",
        "fixture-ir.json",
        "fixture-overlay.json",
        "fixture-catalogue.json",
        "fixture-coverage.json",
    ] {
        write(
            root,
            &format!("source/{name}"),
            &fs::read(stage.join(name))?,
            files,
        )?;
    }
    Ok(())
}

fn file_digest(root: &Path, name: &str) -> Result<String> {
    let path = Path::new(name);
    if path
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("artifact path must be a relative normal path".into());
    }
    let local = root.join(path);
    let resolved = local.canonicalize()?;
    if !resolved.starts_with(root) {
        return Err("artifact symlink escapes bundle".into());
    }
    // Reject links even to an identical file elsewhere in this artifact.
    if local != resolved || !fs::symlink_metadata(&local)?.is_file() {
        return Err(format!("expected a regular artifact file without symlinks: {name}").into());
    }
    if name == "controller/Cargo.lock" {
        return Ok(hash(&packaging::workspace::lock(root)?));
    }
    if name == "source/build-inputs.json" {
        let inputs =
            packaging::fs::read_regular(&local, compiler_core::MAX_BUILD_INPUTS_BYTES as u64)?;
        if inputs.is_empty() {
            return Err("source/build-inputs.json is empty".into());
        }
        return Ok(hash(&inputs));
    }
    let mut reader = packaging::digest::HashingReader::new(fs::File::open(&local)?);
    std::io::copy(&mut reader, &mut std::io::sink())?;
    Ok(reader.finish().0)
}

pub fn verify(root: &Path) -> Result<Value> {
    let (plan, stage) = verified_plan(root)?;
    Ok(
        json!({"status":"integrity-verified","irDigest":plan.ir_digest,"stage":stage,"productionReady":false,"provenanceVerified":false}),
    )
}

/// Return the very plan checked against the complete artifact manifest.
pub fn verified_plan(root: &Path) -> Result<(CompiledPlan, String)> {
    let bytes = packaging::fs::read_regular(&root.join("manifest.json"), 8 * 1024 * 1024)?;
    let manifest: Manifest =
        serde_json::from_value(compiler_core::parse_strict(std::str::from_utf8(&bytes)?)?)?;
    if manifest.schema_version != "apsides.dev/local-artifact/v1" || manifest.production_ready {
        return Err("unsupported artifact or false production readiness claim".into());
    }
    if !matches!(manifest.stage.as_str(), "compiled-source" | "native-binary") {
        return Err("unknown artifact stage".into());
    }
    for required in [
        "ir.json",
        "plan.json",
        "test-plan.json",
        "controller/src/ir.json",
        "controller/Cargo.toml",
        "controller/Cargo.lock",
        "source/build-inputs.json",
        "controller/src/main.rs",
        "BOUNDARY.txt",
    ] {
        if !manifest.files.contains_key(required) {
            return Err(format!("artifact missing required file {required}").into());
        }
    }
    if manifest.stage == "native-binary" && !manifest.files.contains_key("apsides-controller") {
        return Err("native artifact missing binary".into());
    }
    let root = root.canonicalize()?;
    for (name, digest) in &manifest.files {
        if file_digest(&root, name)? != *digest {
            return Err(format!("artifact digest mismatch: {name}").into());
        }
    }
    packaging::workspace::verify(&crate::assets::root()?, &root, &manifest.files)?;
    let plan = parse_and_validate(&fs::read_to_string(root.join("ir.json"))?)?;
    if plan.ir_digest != manifest.ir_digest {
        return Err("IR digest mismatch".into());
    }
    let actual: Value = compiler_core::parse_strict(&fs::read_to_string(root.join("plan.json"))?)?;
    if serde_json::to_value(&plan)? != actual {
        return Err("plan does not match trusted validator output".into());
    }
    let test_plan: Value =
        compiler_core::parse_strict(&fs::read_to_string(root.join("test-plan.json"))?)?;
    if serde_json::to_value(&plan.test_plan)? != test_plan {
        return Err("test plan does not match trusted validator output".into());
    }
    // Every embedded input must be a recorded, verified regular file. Derive
    // the entire source set from the validated plan, including the entry point.
    let mut expected = BTreeMap::from([
        (
            "main.rs".to_owned(),
            hash(controller_entry(&plan).as_bytes()),
        ),
        (
            "ir.json".to_owned(),
            manifest.files.get("ir.json").ok_or("missing IR")?.clone(),
        ),
    ]);
    for handler in &plan.ir.handlers {
        let name = format!("handlers/{}.js", handler.id);
        let digest = format!("sha256:{}", handler.bundle_sha256);
        if manifest.files.get(&format!("controller/src/{name}")) != Some(&digest) {
            return Err(format!(
                "handler {} embedded bundle does not match its declared bundleSha256 or is missing from the manifest",
                handler.id
            )
            .into());
        }
        expected.insert(name, digest);
    }
    if packaging::fs::file_manifest(&root.join("controller/src"))? != expected {
        return Err("controller sources differ from the validated plan".into());
    }
    Ok((plan, manifest.stage))
}

fn prepare_lock(assets: &Path, root: &Path, files: &mut BTreeMap<String, String>) -> Result<()> {
    packaging::workspace::verify(assets, root, files)?;
    packaging::fs::write_new(
        &root.join("controller/Cargo.lock"),
        &fs::read(assets.join("Cargo.lock"))?,
        0o644,
    )?;
    // Start from the compiler's own lock. Cargo adds the generated root package
    // without upgrading versions already selected in that lock; resolution is
    // preparation, and all subsequent native builds require --locked. Host
    // cargo runs with the toolchain the checkout pins (unless RUSTUP_TOOLCHAIN
    // chooses one), wherever the output is, and never installs one.
    let output = packaging::HostCargo::locate(assets)?
        .command()
        .args([
            "metadata",
            "--offline",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(root.canonicalize()?.join("controller/Cargo.toml"))
        .current_dir(assets)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "prepared native dependencies are incomplete; Cargo metadata could not lock the generated controller offline{}",
            if String::from_utf8_lossy(&output.stderr).contains("rustup") {
                format!(
                    " (rustup could not run the pinned toolchain: install the toolchain named in {}, or set RUSTUP_TOOLCHAIN)",
                    assets.join("rust-toolchain.toml").display()
                )
            } else {
                String::new()
            }
        )
        .into());
    }
    files.insert(
        "controller/Cargo.lock".into(),
        hash(&packaging::workspace::lock(root)?),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn path_escape_is_rejected_before_file_access() -> Result<()> {
        let root = std::env::temp_dir().join(format!("apsides-escape-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let mut files = BTreeMap::from([("../escape".into(), "sha256:bad".into())]);
        for path in [
            "ir.json",
            "plan.json",
            "test-plan.json",
            "controller/src/ir.json",
            "controller/Cargo.toml",
            "controller/Cargo.lock",
            "source/build-inputs.json",
            "controller/src/main.rs",
            "BOUNDARY.txt",
        ] {
            files.insert(path.into(), "bad".into());
        }
        let m = Manifest {
            schema_version: "apsides.dev/local-artifact/v1".into(),
            ir_digest: "bad".into(),
            stage: "compiled-source".into(),
            production_ready: false,
            files,
        };
        fs::write(root.join("manifest.json"), serde_json::to_vec(&m)?)?;
        let error = verify(&root).err().ok_or("path escape was accepted")?;
        assert!(
            error.to_string().contains("relative normal path"),
            "{error}"
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
