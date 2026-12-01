//! Compile the program and build its controller image when the previous
//! build in the deploy directory came from different inputs.
//!
//! The deploy directory holds:
//!
//! - `build/`: the artifact of the last successful build, including
//!   `build-result.json`, `image/controller.oci.tar` and `deploy-key`.
//! - `build.source/`: the source compiler's staging directory for it.
//! - `candidate/` and `candidate.source/`: this run's compile, removed or
//!   promoted to `build/` before the command returns.
//! - `apsides.build.json`: the build profile, when `--profile` is not given.
//!
//! The deploy key is a digest of every file the compile wrote, the build
//! profile bytes and the packaging sources this `aps` was built from, so a
//! build is reused only when the build would have had exactly the same
//! inputs.

use crate::{Result, assets, cli};
use compiler_core::CompiledPlan;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

const BUILD: &str = "build";
const CANDIDATE: &str = "candidate";
const KEY_FILE: &str = "deploy-key";
const PROFILE: &str = "apsides.build.json";
const PROFILE_SCHEMA: &str = "apsides.dev/build-profile/v1";
const BUILDER_PIN: &str = "scripts/builder-image/reference";
const RUNTIME_PIN: &str = "scripts/runtime-base/reference";
const SBOM_TOOL: &str = "cargo-cyclonedx";

/// The controller build a deploy uses.
pub struct Built {
    pub plan: CompiledPlan,
    /// The OCI-layout archive of the controller image.
    pub archive: PathBuf,
    /// The image manifest digest, `sha256:<hex>`.
    pub image_digest: String,
    /// The image platform, `linux/amd64` or `linux/arm64`.
    pub platform: String,
    /// Whether this run built the image or reused the previous build.
    pub reused: bool,
}

/// The default deploy directory: `.apsides/deploy` beside the source.
#[must_use]
pub fn default_output(source: &Path) -> PathBuf {
    source
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(".apsides/deploy")
}

/// Compile `arguments.source` and build its controller image unless the
/// previous build in the deploy directory had the same inputs.
///
/// # Errors
/// Fails when the source does not compile, the build profile cannot be read
/// or written, or the native build fails.
pub fn prepare(arguments: &cli::Deploy) -> Result<Built> {
    let output = arguments
        .output
        .clone()
        .unwrap_or_else(|| default_output(&arguments.source));
    fs::create_dir_all(&output).map_err(|error| {
        format!(
            "cannot create the deploy directory {}: {error}",
            output.display()
        )
    })?;
    let output = output.canonicalize()?;
    let profile = match &arguments.profile {
        Some(profile) => profile.clone(),
        None => write_default_profile(&output)?,
    };
    let candidate = output.join(CANDIDATE);
    remove_build(&candidate)?;
    let stage = crate::commands::compile::stage_source(&arguments.source, &candidate)?;
    let plan = crate::source::plan(&stage, cli::Mode::Production)?;
    crate::commands::compile::emit(&plan, &candidate, &stage)?;
    let key = deploy_key(&candidate, &fs::read(&profile)?)?;

    let previous = output.join(BUILD);
    if fs::read_to_string(previous.join(KEY_FILE)).ok().as_deref() == Some(key.as_str())
        && let Ok(result) = read_result(&previous)
    {
        remove_build(&candidate)?;
        return Ok(Built {
            plan,
            archive: previous.join("image/controller.oci.tar"),
            image_digest: result.0,
            platform: result.1,
            reused: true,
        });
    }

    let result = crate::commands::compile::build_native(
        &candidate,
        &stage,
        &profile,
        packaging::Cache::Enabled,
    )?;
    // Nothing reads the vendored build context after a successful build,
    // and it is the largest thing the build leaves behind.
    remove_tree(&with_suffix(&candidate, packaging::context::SUFFIX))?;
    fs::write(candidate.join(KEY_FILE), &key)?;
    remove_build(&previous)?;
    fs::rename(&candidate, &previous)?;
    fs::rename(
        with_suffix(&candidate, ".source"),
        with_suffix(&previous, ".source"),
    )?;
    Ok(Built {
        plan,
        archive: previous.join("image/controller.oci.tar"),
        image_digest: result.image_digest,
        platform: result.platform.as_str().to_owned(),
        reused: false,
    })
}

/// `path` with `suffix` appended to its final component.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// The image digest and platform `build-result.json` in `build` records,
/// when its image archive is present.
fn read_result(build: &Path) -> Result<(String, String)> {
    if !build.join("image/controller.oci.tar").is_file() {
        return Err("the previous build has no image archive".into());
    }
    let result: Value = serde_json::from_slice(&fs::read(build.join("build-result.json"))?)?;
    let digest = result["imageDigest"]
        .as_str()
        .filter(|digest| is_digest(digest))
        .ok_or("build-result.json names no image digest")?;
    let platform = result["platform"]
        .as_str()
        .ok_or("build-result.json names no platform")?;
    Ok((digest.to_owned(), platform.to_owned()))
}

pub(super) fn is_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// The digest of everything the build would read: the compiled artifact at
/// `artifact`, the build profile bytes and this `aps`'s packaging sources.
fn deploy_key(artifact: &Path, profile: &[u8]) -> Result<String> {
    let assets = assets::root()?;
    let packaging = packaging::closure::packaging_files(&assets)
        .map_err(|error| format!("cannot identify the packaging sources: {error}"))?;
    let mut files = Vec::new();
    tree_digests(artifact, artifact, &mut files)?;
    files.sort();
    let document = json!({
        "aps": env!("CARGO_PKG_VERSION"),
        "artifact": files,
        "packaging": packaging
            .iter()
            .map(|file| [file.path.as_str(), file.sha256.as_str()])
            .collect::<Vec<_>>(),
        "profile": format!("sha256:{:x}", Sha256::digest(profile)),
    });
    Ok(compiler_core::digest(&document)?)
}

/// `(relative path, digest)` for every regular file under `directory`.
fn tree_digests(root: &Path, directory: &Path, files: &mut Vec<(String, String)>) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            tree_digests(root, &path, files)?;
        } else if kind.is_file() {
            let relative = path
                .strip_prefix(root)?
                .to_str()
                .ok_or("compiled artifact path is not UTF-8")?
                .to_owned();
            files.push((
                relative,
                format!("sha256:{:x}", Sha256::digest(fs::read(&path)?)),
            ));
        } else {
            return Err(format!("{} is not a regular file", path.display()).into());
        }
    }
    Ok(())
}

/// Remove the artifact `artifact`, its staging directory and any build
/// context left beside it.
fn remove_build(artifact: &Path) -> Result<()> {
    for path in [
        artifact.to_path_buf(),
        with_suffix(artifact, ".source"),
        with_suffix(artifact, packaging::context::SUFFIX),
    ] {
        remove_tree(&path)?;
    }
    Ok(())
}

/// Remove `path` and everything beneath it, including the read-only
/// directories a build publishes.
fn remove_tree(path: &Path) -> Result<()> {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if metadata.is_dir() {
        make_writable(path)?;
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn make_writable(directory: &Path) -> Result<()> {
    let mut permissions = fs::symlink_metadata(directory)?.permissions();
    permissions.set_mode(permissions.mode() | 0o700);
    fs::set_permissions(directory, permissions)?;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            make_writable(&entry.path())?;
        }
    }
    Ok(())
}

/// Write the build profile from the checkout's pins into `output` and return
/// its path.
fn write_default_profile(output: &Path) -> Result<PathBuf> {
    let assets = assets::root()?;
    let pin = |relative: &str| -> Result<String> {
        let path = assets.join(relative);
        let value = fs::read_to_string(&path)
            .map_err(|error| format!("cannot read the image pin {}: {error}", path.display()))?
            .trim()
            .to_owned();
        if value.contains("@sha256:") {
            Ok(value)
        } else {
            Err(format!("{} does not pin an image by digest", path.display()).into())
        }
    };
    let sbom_tool = container::find_on_path(SBOM_TOOL).ok_or_else(|| {
        format!(
            "{SBOM_TOOL} is not on PATH; install cargo-cyclonedx 0.5.9, or pass --profile with \
             its location"
        )
    })?;
    let sbom_tool = sbom_tool.canonicalize()?;
    let document = profile_document(
        &pin(BUILDER_PIN)?,
        &pin(RUNTIME_PIN)?,
        host_platform()?,
        &sbom_tool,
        &format!("sha256:{:x}", Sha256::digest(fs::read(&sbom_tool)?)),
    );
    let path = output.join(PROFILE);
    fs::write(&path, serde_json::to_vec(&document)?)?;
    Ok(path)
}

fn profile_document(
    builder: &str,
    runtime: &str,
    platform: &str,
    sbom_tool: &Path,
    sbom_tool_sha256: &str,
) -> Value {
    json!({
        "schemaVersion": PROFILE_SCHEMA,
        "builderImage": builder,
        "runtimeImage": runtime,
        "platform": platform,
        "sbomTool": sbom_tool,
        "sbomToolSha256": sbom_tool_sha256,
        "sourceDateEpoch": 0,
    })
}

/// The Linux platform matching this host's architecture, which is what a
/// local kind cluster's nodes run.
fn host_platform() -> Result<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Ok("linux/amd64"),
        "aarch64" => Ok("linux/arm64"),
        other => Err(format!(
            "cannot choose a controller platform for host architecture {other}; pass --profile"
        )
        .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error + Send + Sync>>;

    #[test]
    fn the_default_output_sits_beside_the_source() {
        assert_eq!(
            default_output(Path::new("examples/events/program.tsx")),
            PathBuf::from("examples/events/.apsides/deploy")
        );
        assert_eq!(
            default_output(Path::new("program.tsx")),
            PathBuf::from("./.apsides/deploy")
        );
    }

    #[test]
    fn the_default_profile_is_one_packaging_accepts() -> TestResult {
        let directory = tempfile::tempdir()?;
        let tool = directory.path().join("cargo-cyclonedx");
        fs::write(&tool, b"tool")?;
        let document = profile_document(
            "rust@sha256:82150a52ec202c1b14d7817e14516c392bb7f5cfebd88f1ed531cb37ebd39922",
            "gcr.io/distroless/cc-debian12@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f",
            host_platform()?,
            &tool,
            &format!("sha256:{:x}", Sha256::digest(b"tool")),
        );
        let path = directory.path().join(PROFILE);
        fs::write(&path, serde_json::to_vec(&document)?)?;
        let (profile, _) = packaging::profile::read(&path)?;
        assert_eq!(profile.platform.as_str(), host_platform()?);
        assert_eq!(profile.sbom_tool, tool);
        Ok(())
    }

    #[test]
    fn the_checkout_pins_both_images_by_digest() -> TestResult {
        let assets = assets::root()?;
        for pin in [BUILDER_PIN, RUNTIME_PIN] {
            let value = fs::read_to_string(assets.join(pin))?;
            assert!(value.trim().contains("@sha256:"), "{pin}: {value}");
        }
        Ok(())
    }

    #[test]
    fn the_deploy_key_follows_every_input() -> TestResult {
        let directory = tempfile::tempdir()?;
        let artifact = directory.path().join("artifact");
        fs::create_dir_all(artifact.join("controller/src"))?;
        fs::write(artifact.join("ir.json"), b"{}")?;
        fs::write(artifact.join("controller/src/main.rs"), b"fn main() {}")?;
        let key = deploy_key(&artifact, b"profile")?;
        assert!(is_digest(&key));
        assert_eq!(deploy_key(&artifact, b"profile")?, key);
        assert_ne!(deploy_key(&artifact, b"other profile")?, key);
        fs::write(artifact.join("controller/src/main.rs"), b"fn main() { }")?;
        assert_ne!(deploy_key(&artifact, b"profile")?, key);
        Ok(())
    }

    #[test]
    fn read_only_build_outputs_are_removed() -> TestResult {
        let directory = tempfile::tempdir()?;
        let artifact = directory.path().join("build");
        let context = with_suffix(&artifact, packaging::context::SUFFIX);
        for path in [&artifact, &context] {
            fs::create_dir_all(path.join("nested"))?;
            fs::write(path.join("nested/file"), b"x")?;
            fs::set_permissions(path.join("nested"), fs::Permissions::from_mode(0o555))?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o555))?;
        }
        remove_build(&artifact)?;
        assert!(!artifact.exists() && !context.exists());
        remove_build(&artifact)?;
        Ok(())
    }

    #[test]
    fn a_previous_build_without_its_image_is_not_reused() -> TestResult {
        let directory = tempfile::tempdir()?;
        fs::write(
            directory.path().join("build-result.json"),
            serde_json::to_vec(&json!({"imageDigest": format!("sha256:{}", "a".repeat(64)),
                "platform": "linux/arm64"}))?,
        )?;
        assert!(read_result(directory.path()).is_err());
        fs::create_dir(directory.path().join("image"))?;
        fs::write(directory.path().join("image/controller.oci.tar"), b"")?;
        assert_eq!(
            read_result(directory.path())?,
            (
                format!("sha256:{}", "a".repeat(64)),
                "linux/arm64".to_owned()
            )
        );
        Ok(())
    }
}
