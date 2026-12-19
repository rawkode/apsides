//! Portable controller sources. The installed assets are always the authority,
//! including when a local manifest has been rewritten to match different bytes.

use crate::{
    Error, Result, Stage,
    context::ALLOWED_CRATES,
    digest::digest,
    fs::{file_manifest, read_regular, write_new},
};
use std::{collections::BTreeMap, fs, io, path::Path};

/// Both a compiled controller and the isolated build use this exact layout.
pub const CONTROLLER_MANIFEST: &str = "[package]\nname = \"controller\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n\n[dependencies]\nruntime = { path = \"../workspace/crates/runtime\" }\n";

type Files = BTreeMap<String, String>;
const MANIFEST_LIMIT: u64 = 1024 * 1024;
// Same per-file bound as the distributed CLI assets.
const SOURCE_LIMIT: u64 = 128 * 1024 * 1024;

fn fail(detail: impl Into<String>) -> Error {
    Error::new(Stage::Context, detail)
}

fn directory(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        Ok(())
    } else {
        Err(fail(format!(
            "expected a real directory at {}",
            path.display()
        )))
    }
}

fn reject_input(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(fail(format!(
            "unexpected controller build input {}",
            path.display()
        ))),
    }
}

fn manifest(path: &Path) -> Result<Vec<u8>> {
    read_regular(path, MANIFEST_LIMIT)
        .map_err(|e| fail(format!("cannot read {}: {e}", path.display())))
}

// Only the workspace manifest and the runtime crates' Cargo.toml and Rust
// sources belong in a local artifact. Do not copy the checkout, .cargo, test
// fixtures, the compiler, or a dependency cache.
fn installed<'a>(assets: &Path, names: impl IntoIterator<Item = &'a str>) -> Result<Files> {
    directory(&assets.join("crates"))?;
    let mut files = Files::from([(
        "Cargo.toml".into(),
        digest(&manifest(&assets.join("Cargo.toml"))?),
    )]);
    for name in names {
        if !ALLOWED_CRATES.contains(&name) {
            return Err(fail("unapproved local controller dependency"));
        }
        let root = assets.join("crates").join(name);
        directory(&root)?;
        // Cargo would automatically include this file in the installed crate.
        reject_input(&root.join("build.rs"))?;
        let src = root.join("src");
        directory(&src)?;
        files.insert(
            format!("crates/{name}/Cargo.toml"),
            digest(&manifest(&root.join("Cargo.toml"))?),
        );
        let sources = file_manifest(&src)
            .map_err(|e| fail(format!("cannot inventory {}: {e}", src.display())))?;
        for (path, hash) in sources {
            if Path::new(&path).extension() != Some(std::ffi::OsStr::new("rs")) {
                return Err(fail(format!(
                    "unexpected non-Rust controller source in {name}/src/{path}"
                )));
            }
            files.insert(format!("crates/{name}/src/{path}"), hash);
        }
    }
    Ok(files)
}

fn inventory(root: &Path) -> Result<Files> {
    let path = root.join("workspace");
    directory(&path)?;
    file_manifest(&path).map_err(|e| fail(format!("invalid controller workspace: {e}")))
}

/// Copy the installed source closure into a new artifact, recording each digest.
///
/// # Errors
/// Rejects links, unexpected source types, unreadable files and existing destinations.
pub fn emit(assets: &Path, artifact: &Path) -> Result<Files> {
    copy(assets, artifact, ALLOWED_CRATES)
}

// Stage from the installation even when an identical copy ships in the artifact.
pub(crate) fn stage(assets: &Path, root: &Path, names: &[String], recorded: &Files) -> Result<()> {
    let staged = copy(assets, root, names.iter().map(String::as_str))?;
    // Compare in both directions. A removed file has no staged digest to check.
    let selected = recorded.iter().filter(|(path, _)| {
        path.as_str() == "workspace/Cargo.toml"
            || path
                .strip_prefix("workspace/crates/")
                .and_then(|rest| rest.split_once('/'))
                .is_some_and(|(name, _)| names.iter().any(|selected| selected == name))
    });
    if !staged.iter().eq(selected) {
        return Err(fail(
            "installed controller workspace changed during preparation",
        ));
    }
    Ok(())
}

fn copy<'a>(assets: &Path, root: &Path, names: impl IntoIterator<Item = &'a str>) -> Result<Files> {
    let expected = installed(assets, names)?;
    let dst = root.join("workspace");
    fs::create_dir(&dst).map_err(|e| fail(format!("cannot create {}: {e}", dst.display())))?;
    for relative in expected.keys() {
        let path = dst.join(relative);
        let source = assets.join(relative);
        let bytes = read_regular(&source, SOURCE_LIMIT)
            .map_err(|e| fail(format!("cannot copy {}: {e}", source.display())))?;
        let parent = path
            .parent()
            .ok_or_else(|| fail("workspace path has no parent"))?;
        fs::create_dir_all(parent)
            .and_then(|()| write_new(&path, &bytes, 0o644))
            .map_err(|e| fail(format!("cannot publish {}: {e}", path.display())))?;
    }
    if inventory(root)? != expected {
        return Err(fail("installed controller sources changed during staging"));
    }
    Ok(expected
        .into_iter()
        .map(|(p, h)| (format!("workspace/{p}"), h))
        .collect())
}

/// Read the resolved controller lock from a completed artifact.
///
/// # Errors
/// Rejects empty files, symbolic links and locks over the native context limit.
pub fn lock(root: &Path) -> Result<Vec<u8>> {
    directory(&root.join("controller"))?;
    let bytes = read_regular(
        &root.join("controller/Cargo.lock"),
        crate::context::MAX_LOCK_BYTES,
    )
    .map_err(|e| fail(format!("cannot read controller/Cargo.lock: {e}")))?;
    if bytes.is_empty() {
        return Err(fail("controller/Cargo.lock is empty"));
    }
    Ok(bytes)
}

/// Recheck the controller dependency and complete workspace against both the
/// recorded digests and the installation before Cargo reads the local package.
///
/// # Errors
/// Refuses changed inputs, including substitutions recorded in a modified manifest.
pub fn verify(assets: &Path, root: &Path, recorded: &Files) -> Result<()> {
    directory(&root.join("controller"))?;
    for path in [".cargo", "controller/.cargo", "controller/build.rs"] {
        reject_input(&root.join(path))?;
    }
    let name = "controller/Cargo.toml";
    let bytes = manifest(&root.join(name))?;
    if bytes != CONTROLLER_MANIFEST.as_bytes() || recorded.get(name) != Some(&digest(&bytes)) {
        return Err(fail(
            "generated controller/Cargo.toml differs from the supported runtime dependency contract",
        ));
    }
    let actual = inventory(root)?;
    if actual != installed(assets, ALLOWED_CRATES)? {
        return Err(fail(
            "controller workspace differs from the installed runtime sources",
        ));
    }
    let listed = recorded
        .iter()
        .filter_map(|(name, hash)| name.strip_prefix("workspace/").map(|p| (p, hash)));
    if !listed.eq(actual.iter().map(|(p, h)| (p.as_str(), h))) {
        return Err(fail(
            "controller workspace differs from its recorded inventory",
        ));
    }
    Ok(())
}
