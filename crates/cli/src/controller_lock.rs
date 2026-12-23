//! Resolve the generated controller once, when compiling the CLI. The same
//! lock travels with every artifact, including on machines without Rust.

use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Stdio},
};

include!("../../packaging/src/controller_manifest.rs");

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    for name in ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml"] {
        println!("cargo::rerun-if-changed={}", root.join(name).display());
    }
    for entry in fs::read_dir(root.join("crates"))? {
        let manifest = entry?.path().join("Cargo.toml");
        if manifest.is_file() {
            println!("cargo::rerun-if-changed={}", manifest.display());
        }
    }

    let dir = PathBuf::from(env::var("OUT_DIR")?).join("controller");
    fs::create_dir_all(dir.join("src"))?;
    let runtime = root.join("crates/runtime");
    let manifest = controller_manifest!("", "@runtime@")
        .replace("\"@runtime@\"", &serde_json::to_string(&runtime)?);
    fs::write(dir.join("Cargo.toml"), manifest)?;
    fs::write(dir.join("src/main.rs"), b"")?;
    // Keep the versions selected by the workspace. Cargo adds the controller
    // package and prunes unrelated packages. Filtering avoids fetching other
    // targets' crate sources and still produces a complete portable lock.
    fs::copy(root.join("Cargo.lock"), dir.join("Cargo.lock"))?;
    let status = Command::new(env::var("CARGO")?)
        .args([
            "metadata",
            "--offline",
            "--format-version",
            "1",
            "--filter-platform",
        ])
        .arg(env::var("TARGET")?)
        .arg("--manifest-path")
        .arg(dir.join("Cargo.toml"))
        .current_dir(root)
        .stdout(Stdio::null())
        .status()?;
    if !status.success() {
        return Err("cannot lock the controller offline, run `cargo fetch --locked` first".into());
    }
    Ok(())
}
