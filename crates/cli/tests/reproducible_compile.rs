//! Two compilations of one program produce the same bytes.
//!
//! `aps compile` of `examples/web-application` into two fresh directories
//! must give identical trees: the IR, the compiled plan, the build inputs
//! the native build binds, the generated controller source and the manifest
//! of file digests. This is the compile half of spec §28's reproducibility
//! row; `cuenv task reproducibleBuild` checks the native half.
//!
//! The compiler runs under Bun with the repository's installed modules, as
//! every `aps compile` does (`cuenv task install`).
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Files a compilation must write, each of which must match byte for byte.
const BOUND: [&str; 10] = [
    "ir.json",
    "plan.json",
    "manifest.json",
    "surface.json",
    "source/build-inputs.json",
    "controller/Cargo.lock",
    "controller/Cargo.toml",
    "controller/workspace/Cargo.toml",
    "controller/workspace/crates/runtime/src/lib.rs",
    "controller/workspace/crates/engine/src/lib.rs",
];

fn compile(source: &Path, output: &Path) -> Result {
    let result = Command::new(env!("CARGO_BIN_EXE_aps"))
        .arg("compile")
        .arg("--source")
        .arg(source)
        .arg("--output")
        .arg(output)
        .output()?;
    if !result.status.success() {
        return Err(format!(
            "aps compile failed: {}",
            String::from_utf8_lossy(&result.stderr)
        )
        .into());
    }
    Ok(())
}

#[test]
fn bun_only_compilation_emits_a_frozen_controller_lock() -> Result {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/web-application/program.tsx")
        .canonicalize()?;
    let temp = tempfile::tempdir()?;
    let bin = temp.path().join("bin");
    fs::create_dir(&bin)?;
    let path = std::env::var_os("PATH").ok_or("missing PATH")?;
    let bun = std::env::split_paths(&path)
        .map(|dir| dir.join("bun"))
        .find(|file| file.is_file())
        .ok_or("missing Bun")?;
    std::os::unix::fs::symlink(bun.canonicalize()?, bin.join("bun"))?;
    let out = temp.path().join("compiled");
    let result = Command::new(env!("CARGO_BIN_EXE_aps"))
        .arg("compile")
        .arg("--source")
        .arg(source)
        .arg("--output")
        .arg(&out)
        .env_clear()
        .env("HOME", temp.path())
        .env("PATH", bin)
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    // The portable workspace must accept the embedded lock without updating it.
    let metadata = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--frozen",
            "--manifest-path",
        ])
        .arg(out.join("controller/Cargo.toml"))
        .output()?;
    assert!(
        metadata.status.success(),
        "{}",
        String::from_utf8_lossy(&metadata.stderr)
    );
    Ok(())
}

#[test]
fn local_verification_requires_regular_recorded_inputs_and_lock() -> Result {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/web-application/program.tsx")
        .canonicalize()?;
    let directory = tempfile::tempdir()?;
    let out = directory.path().join("compiled");
    compile(&source, &out)?;
    let verify = || {
        Command::new(env!("CARGO_BIN_EXE_aps"))
            .arg("verify")
            .arg("--artifact")
            .arg(&out)
            .output()
    };
    assert!(verify()?.status.success());
    let path = out.join("manifest.json");
    let original = fs::read(&path)?;
    for required in ["controller/Cargo.lock", "source/build-inputs.json"] {
        let mut incomplete: serde_json::Value = serde_json::from_slice(&original)?;
        incomplete["files"]
            .as_object_mut()
            .ok_or("files missing")?
            .remove(required)
            .ok_or("expected file missing")?;
        fs::write(&path, serde_json::to_vec(&incomplete)?)?;
        let refused = verify()?;
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains(required));
        fs::write(&path, &original)?;
    }
    for name in [
        "controller/Cargo.lock",
        "source/build-inputs.json",
        "source",
        "manifest.json",
    ] {
        let item = out.join(name);
        let saved = out.join("saved-bytes");
        fs::rename(&item, &saved)?;
        assert!(!verify()?.status.success());
        std::os::unix::fs::symlink(&saved, &item)?;
        assert!(
            !verify()?.status.success(),
            "accepted symbolic link at {name}"
        );
        fs::remove_file(&item)?;
        fs::rename(&saved, &item)?;
        assert!(verify()?.status.success());
    }
    Ok(())
}

#[test]
fn embedded_sources_must_match_both_the_manifest_and_the_plan() -> Result {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/reactive/program.tsx")
        .canonicalize()?;
    let temp = tempfile::tempdir()?;
    let out = temp.path().join("compiled");
    compile(&source, &out)?;
    let verify = || {
        Command::new(env!("CARGO_BIN_EXE_aps"))
            .arg("verify")
            .arg("--artifact")
            .arg(&out)
            .output()
    };
    assert!(verify()?.status.success());
    let path = out.join("manifest.json");
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    let name = "controller/src/handlers/config.js";
    let item = out.join(name);
    let mut incomplete = manifest.clone();
    incomplete["files"]
        .as_object_mut()
        .ok_or("files missing")?
        .remove(name)
        .ok_or("config handler missing")?;
    fs::write(&path, serde_json::to_vec(&incomplete)?)?;
    assert!(!verify()?.status.success(), "handler omitted from manifest");
    let saved = out.join("saved-handler");
    fs::rename(&item, &saved)?;
    std::os::unix::fs::symlink(&saved, &item)?;
    assert!(!verify()?.status.success(), "unlisted handler symlink");
    fs::write(&path, serde_json::to_vec(&manifest)?)?;
    assert!(!verify()?.status.success(), "listed handler symlink");
    fs::remove_file(&item)?;
    fs::rename(&saved, &item)?;
    assert!(verify()?.status.success());

    // Rehashing a local file cannot override the validated program.
    let extra = "controller/src/lib.rs";
    for name in [
        name,
        "controller/src/main.rs",
        "controller/src/ir.json",
        "controller/Cargo.lock",
        extra,
    ] {
        let item = out.join(name);
        let mut changed = manifest.clone();
        let original = (name != extra).then(|| fs::read(&item)).transpose()?;
        let bytes = b"// different source";
        fs::write(&item, bytes)?;
        if name == extra {
            assert!(!verify()?.status.success(), "unlisted extra source");
        }
        changed["files"][name] = packaging::digest::digest(bytes).into();
        fs::write(&path, serde_json::to_vec(&changed)?)?;
        assert!(!verify()?.status.success(), "accepted rewritten {name}");
        if let Some(bytes) = original {
            fs::write(&item, bytes)?;
        } else {
            fs::remove_file(&item)?;
        }
        fs::write(&path, serde_json::to_vec(&manifest)?)?;
    }
    assert!(verify()?.status.success());
    Ok(())
}

/// Every regular file under `root`, by its path relative to `root`.
fn tree(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                files.insert(
                    entry.path().strip_prefix(root)?.to_path_buf(),
                    fs::read(entry.path())?,
                );
            } else {
                return Err(format!("{} is not a regular file", entry.path().display()).into());
            }
        }
    }
    Ok(files)
}

#[test]
fn compiling_a_program_twice_gives_identical_artifacts() -> Result {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/web-application/program.tsx")
        .canonicalize()?;
    let directory = tempfile::tempdir()?;
    let first = directory.path().join("first");
    let second = directory.path().join("second-compilation");
    compile(&source, &first)?;
    compile(&source, &second)?;
    let (first, second) = (tree(&first)?, tree(&second)?);
    for bound in BOUND {
        assert!(
            first.contains_key(Path::new(bound)),
            "aps compile wrote no {bound}"
        );
    }
    let differing = first
        .keys()
        .chain(second.keys())
        .filter(|path| first.get(*path) != second.get(*path))
        .collect::<Vec<_>>();
    assert!(
        differing.is_empty(),
        "two compilations differ in {differing:?}"
    );
    Ok(())
}
