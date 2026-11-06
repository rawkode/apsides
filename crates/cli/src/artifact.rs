//! The compiled artifact: emission, its source record, and integrity checks.

pub mod input;

use crate::Result;
use compiler_core::{CompiledPlan, Handler, Middleware, parse_and_validate};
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
    embed_middlewares(plan, output, stage, &mut files)?;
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
    let runtime_path = assets.join("crates/runtime").canonicalize()?;
    let manifest = packaging::controller_manifest(&serde_json::to_string(
        runtime_path.to_str().ok_or("non UTF-8 runtime path")?,
    )?);
    write(
        output,
        "controller/Cargo.toml",
        manifest.as_bytes(),
        &mut files,
    )?;
    let startup = if plan.ir.middlewares.is_empty() {
        "runtime::start(include_str!(\"ir.json\"), HANDLERS)"
    } else {
        "runtime::start_with_middleware(include_str!(\"ir.json\"), HANDLERS, MIDDLEWARES)"
    };
    let middleware_declaration = if plan.ir.middlewares.is_empty() {
        String::new()
    } else {
        format!(
            "const MIDDLEWARES: &[(&str, &str)] = &[{}];\n\n",
            middleware_consts(&plan.ir.middlewares)
        )
    };
    let main_rs = format!(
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
         {middleware_declaration}fn main() {{\n    \
             if let Err(error) = {startup} {{\n        \
                 let _ = writeln!(std::io::stderr().lock(), \"apsides controller: {{error}}\");\n        \
                 std::process::exit(1);\n    \
             }}\n\
         }}\n",
        handlers = handler_consts(&plan.ir.handlers),
    );
    write(
        output,
        "controller/src/main.rs",
        main_rs.as_bytes(),
        &mut files,
    )?;
    write_boundary(plan, output, &mut files)?;
    let manifest = Manifest {
        schema_version: "apsides.dev/local-artifact/v1".into(),
        ir_digest: plan.ir_digest.clone(),
        stage: "compiled-source".into(),
        production_ready: false,
        files,
    };
    fs::write(
        output.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(())
}

fn write_boundary(
    plan: &CompiledPlan,
    output: &Path,
    files: &mut BTreeMap<String, String>,
) -> Result<()> {
    let boundary = "This is a local native compilation artifact. It is not a production OCI bundle.\nDeployment remains blocked until provenance, image identity, platform ceiling, claims, short-lived credentials, and generation transition gates pass.\nThe generated Rust embeds validated IR and the program's locked, bundled handler modules. Only the controller's embedded handler engine evaluates those bundles; the TSX program itself is never evaluated at runtime.\nCargo dependencies currently resolve from the prepared local cache. Cross-host reproducibility is not yet established.\n";
    if plan.ir.middlewares.is_empty() {
        write(output, "BOUNDARY.txt", boundary.as_bytes(), files)
    } else {
        let boundary = boundary.replace(
            "The generated Rust embeds validated IR and the program's locked, bundled handler modules. Only the controller's embedded handler engine evaluates those bundles;",
            "The generated Rust embeds validated IR and the program's locked, bundled event handler and Deployment middleware modules. Only the controller's embedded engines evaluate those runtime bundles;",
        );
        write(output, "BOUNDARY.txt", boundary.as_bytes(), files)
    }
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

fn middleware_consts(middlewares: &[Middleware]) -> String {
    middlewares
        .iter()
        .map(|middleware| {
            format!(
                "({:?}, include_str!({:?}))",
                middleware.id,
                format!("middlewares/{}.js", middleware.id)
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

/// Runtime modules are embedded only after matching the independently validated
/// IR digest; source-stage bytes alone never authorize executable code.
fn embed_middlewares(
    plan: &CompiledPlan,
    output: &Path,
    stage: &Path,
    files: &mut BTreeMap<String, String>,
) -> Result<()> {
    if plan.ir.middlewares.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(output.join("controller/src/middlewares"))?;
    for middleware in &plan.ir.middlewares {
        let bundle = fs::read(
            stage
                .join("middlewares")
                .join(format!("{}.js", middleware.id)),
        )
        .map_err(|_| {
            format!(
                "middleware {} bundle is missing from the source stage",
                middleware.id
            )
        })?;
        if hash(&bundle) != format!("sha256:{}", middleware.bundle_sha256) {
            return Err(format!(
                "middleware {} bundle does not match its declared bundleSha256",
                middleware.id
            )
            .into());
        }
        write(
            output,
            &format!("controller/src/middlewares/{}.js", middleware.id),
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

pub fn record_source(root: &Path, stage: &Path) -> Result<()> {
    let mut manifest: Manifest = serde_json::from_value(compiler_core::parse_strict(
        &fs::read_to_string(root.join("manifest.json"))?,
    )?)?;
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
            &mut manifest.files,
        )?;
    }
    fs::write(
        root.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(())
}

pub fn verify(root: &Path) -> Result<Value> {
    let manifest: Manifest = serde_json::from_value(compiler_core::parse_strict(
        &fs::read_to_string(root.join("manifest.json"))?,
    )?)?;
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
        "controller/src/main.rs",
        "BOUNDARY.txt",
    ] {
        if !manifest.files.contains_key(required) {
            return Err(format!("artifact missing required file {required}").into());
        }
    }
    if manifest.stage == "native-binary"
        && (!manifest.files.contains_key("apsides-controller")
            || !manifest.files.contains_key("controller/Cargo.lock"))
    {
        return Err("native artifact missing binary or dependency lock".into());
    }
    let root = root.canonicalize()?;
    for (name, digest) in &manifest.files {
        let path = Path::new(name);
        if path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err("artifact path must be a relative normal path".into());
        }
        let resolved = root.join(path).canonicalize()?;
        if !resolved.starts_with(&root) {
            return Err("artifact symlink escapes bundle".into());
        }
        if hash(&fs::read(&resolved)?) != *digest {
            return Err(format!("artifact digest mismatch: {name}").into());
        }
    }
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
    for handler in &plan.ir.handlers {
        let bundle = fs::read(
            root.join("controller/src/handlers")
                .join(format!("{}.js", handler.id)),
        )?;
        if hash(&bundle) != format!("sha256:{}", handler.bundle_sha256) {
            return Err(format!(
                "handler {} embedded bundle does not match its declared bundleSha256",
                handler.id
            )
            .into());
        }
    }
    for middleware in &plan.ir.middlewares {
        let name = format!("controller/src/middlewares/{}.js", middleware.id);
        if !manifest.files.contains_key(&name) {
            return Err(format!(
                "middleware {} embedded bundle is missing from the artifact manifest",
                middleware.id
            )
            .into());
        }
        let bundle = fs::read(root.join(&name))?;
        if hash(&bundle) != format!("sha256:{}", middleware.bundle_sha256) {
            return Err(format!(
                "middleware {} embedded bundle does not match its declared bundleSha256",
                middleware.id
            )
            .into());
        }
    }
    if fs::read(root.join("ir.json"))? != fs::read(root.join("controller/src/ir.json"))? {
        return Err("embedded controller IR mismatch".into());
    }
    Ok(
        json!({"status":"integrity-verified","irDigest":plan.ir_digest,"stage":manifest.stage,"productionReady":false,"provenanceVerified":false}),
    )
}

pub fn prepare_lock(root: &Path) -> Result<()> {
    let assets = crate::assets::root()?;
    fs::copy(
        assets.join("Cargo.lock"),
        root.join("controller/Cargo.lock"),
    )?;
    // Start from the compiler's own lock. Cargo adds the generated root package
    // without upgrading versions already selected in that lock; resolution is
    // preparation, and all subsequent native builds require --locked. Host
    // cargo runs with the toolchain the checkout pins (unless RUSTUP_TOOLCHAIN
    // chooses one), wherever the output is, and never installs one.
    let output = packaging::HostCargo::locate(&assets)?
        .command()
        .args([
            "metadata",
            "--offline",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(root.join("controller/Cargo.toml"))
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
    let mut manifest: Manifest = serde_json::from_value(compiler_core::parse_strict(
        &fs::read_to_string(root.join("manifest.json"))?,
    )?)?;
    manifest.files.insert(
        "controller/Cargo.lock".into(),
        hash(&fs::read(root.join("controller/Cargo.lock"))?),
    );
    fs::write(
        root.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn middleware_plan(bundle: &[u8]) -> Result<CompiledPlan> {
        let source = json!({"file":"program.tsx","line":1,"column":1});
        let target = json!({
            "id":"api","apiVersion":"apps/v1","kind":"Deployment","name":"api","namespace":"workload",
            "desired":{"apiVersion":"apps/v1","kind":"Deployment","metadata":{"name":"api","namespace":"workload"},
                "spec":{"replicas":3,"selector":{"matchLabels":{"app":"api"}},"template":{"metadata":{"labels":{"app":"api"}},"spec":{"containers":[{"name":"api","image":"api:v1"}]}}}},
            "lifecycle":{"deletionPolicy":"orphan"},"source":source
        });
        let mut variant = target.clone();
        variant["id"] = json!("api-green");
        variant["name"] = json!("api-green");
        variant["desired"]["metadata"]["name"] = json!("api-green");
        variant["middlewareOwner"] = json!("api-middleware");
        for path in [
            "/spec/selector/matchLabels",
            "/spec/template/metadata/labels",
        ] {
            let labels = variant["desired"]
                .pointer_mut(path)
                .and_then(Value::as_object_mut)
                .ok_or("fixture labels are missing")?;
            labels.insert("apsides.dev/middleware".into(), json!("api-middleware"));
            labels.insert("apsides.dev/variant".into(), json!("green"));
        }
        let ir = json!({
            "schemaVersion":compiler_core::IR_SCHEMA,
            "domain":{"id":"example","namespace":"workload","controlNamespace":"control","clusterBinding":"cluster","policyRef":"policy","enforcement":"api-bound","minKubernetesVersion":"1.34",
                "budgets":{"maxResources":8,"maxInputs":8,"maxReactions":8,"maxObjectBytes":262_144,"maxQueueDepth":8,"maxConcurrentRequests":2}},
            "resources":[variant],"inputs":[],"reactions":[],"handlers":[],"outputs":[],
            "middlewares":[{"id":"api-middleware","target":target,"module":"rollout.ts","export":"default","config":{},
                "variants":[{"key":"green","resource":"api-green"}],"egress":[],"services":[],"applyFields":["spec.replicas"],
                "bundleSha256":format!("{:x}",Sha256::digest(bundle)),"source":source}],
            "provenance":{"compiler":"apsides/0.1","inputs":[{"path":"program.tsx","sha256":"0".repeat(64)},{"path":"rollout.ts","sha256":"1".repeat(64)}]}
        });
        Ok(parse_and_validate(&ir.to_string())?)
    }

    #[test]
    fn middleware_bundles_are_embedded_and_verified_against_ir() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let stage = directory.path().join("stage");
        fs::create_dir_all(stage.join("middlewares"))?;
        let bundle = b"export default async function rollout() {}";
        fs::write(stage.join("middlewares/api-middleware.js"), bundle)?;
        let plan = middleware_plan(bundle)?;
        let output = directory.path().join("artifact");
        emit(&plan, &output, &stage)?;
        let main = fs::read_to_string(output.join("controller/src/main.rs"))?;
        assert!(main.contains("include_str!(\"middlewares/api-middleware.js\")"));
        let boundary = fs::read_to_string(output.join("BOUNDARY.txt"))?;
        assert!(boundary.contains("event handler and Deployment middleware modules"));
        assert!(!boundary.contains("embedded handler engine evaluates those bundles"));
        assert!(main.contains(
            "runtime::start_with_middleware(include_str!(\"ir.json\"), HANDLERS, MIDDLEWARES)"
        ));
        assert_eq!(verify(&output)?["status"], "integrity-verified");

        // A rewritten manifest cannot authorize code that differs from the IR.
        let name = "controller/src/middlewares/api-middleware.js";
        let tampered = b"export default async function attacker() {}";
        fs::write(output.join(name), tampered)?;
        let mut manifest: Manifest =
            serde_json::from_slice(&fs::read(output.join("manifest.json"))?)?;
        manifest.files.insert(name.into(), hash(tampered));
        fs::write(output.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
        let error = verify(&output)
            .err()
            .ok_or("tampered middleware was accepted")?;
        assert!(error.to_string().contains("declared bundleSha256"));

        fs::write(output.join(name), bundle)?;
        manifest.files.remove(name);
        fs::write(output.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
        let error = verify(&output)
            .err()
            .ok_or("unrecorded middleware was accepted")?;
        assert!(
            error
                .to_string()
                .contains("missing from the artifact manifest")
        );
        Ok(())
    }

    #[test]
    fn middleware_source_stage_rejects_missing_or_mismatched_bundles() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let stage = directory.path().join("stage");
        fs::create_dir_all(stage.join("middlewares"))?;
        let plan = middleware_plan(b"approved source")?;
        let output = directory.path().join("missing");
        let error = emit(&plan, &output, &stage)
            .err()
            .ok_or("missing middleware bundle was accepted")?;
        assert!(error.to_string().contains("missing from the source stage"));
        fs::write(stage.join("middlewares/api-middleware.js"), b"other source")?;
        let error = emit(&plan, &directory.path().join("mismatched"), &stage)
            .err()
            .ok_or("mismatched middleware bundle was accepted")?;
        assert!(error.to_string().contains("declared bundleSha256"));
        Ok(())
    }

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
