use crate::{Result, reject};
use compiler_core::{CompiledPlan, canonical_bytes, digest, parse_and_validate, parse_bounded};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Component, Path},
};

pub(crate) const MAX_DOCUMENT: u64 = 8 * 1024 * 1024;
const MAX_BINARY: u64 = 128 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ReleaseMode {
    Production,
    Fixture,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReleaseManifest {
    pub schema_version: String,
    pub mode: ReleaseMode,
    pub ir_digest: String,
    pub image: Image,
    pub source: Source,
    pub compiler_digest: String,
    pub binary_digest: String,
    pub files: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Image {
    pub reference: String,
    pub platform: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Source {
    pub repository: String,
    pub commit: String,
    pub inputs_digest: String,
}

/// A signed, policy-approved artifact usable by deployment after platform checks.
///
/// This establishes integrity and provenance; per-program behaviour is covered
/// by `aps test`, not by anything recorded in the release.
#[derive(Debug)]
pub struct IntegrityVerifiedCandidate {
    pub(crate) manifest: ReleaseManifest,
    pub(crate) compiled: CompiledPlan,
    pub(crate) release_digest: String,
    pub(crate) provenance_digest: String,
    pub(crate) trust_policy_digest: String,
}

impl IntegrityVerifiedCandidate {
    #[must_use]
    pub const fn manifest(&self) -> &ReleaseManifest {
        &self.manifest
    }
    #[must_use]
    pub const fn compiled(&self) -> &CompiledPlan {
        &self.compiled
    }
    #[must_use]
    pub fn release_digest(&self) -> &str {
        &self.release_digest
    }
    #[must_use]
    pub fn provenance_digest(&self) -> &str {
        &self.provenance_digest
    }
    #[must_use]
    pub fn trust_policy_digest(&self) -> &str {
        &self.trust_policy_digest
    }
}

pub(crate) fn raw_digest(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}
pub(crate) fn is_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
pub(crate) fn bounded_read(path: &Path, max: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return reject("document exceeds the release size limit");
    }
    Ok(bytes)
}
/// `document` names what is being parsed (e.g. `"build-inputs.json"`), so a
/// document other than IR that exceeds `MAX_DOCUMENT` gets an error that
/// says so, rather than a misleading IR-specific one regardless of which
/// document actually exceeded its limit.
pub(crate) fn json(bytes: &[u8], document: &str) -> Result<Value> {
    let input = std::str::from_utf8(bytes)
        .map_err(|_| crate::Error::Rejected("document is not UTF-8".into()))?;
    let max = usize::try_from(MAX_DOCUMENT)
        .map_err(|_| crate::Error::Rejected("document size limit overflow".into()))?;
    Ok(parse_bounded(input, max, document)?)
}
pub(crate) fn contained(root: &Path, name: &str) -> Result<std::path::PathBuf> {
    if name.is_empty()
        || Path::new(name)
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return reject("release path is not a normal relative file path");
    }
    let path = root.join(name);
    // A promoted release is a regular immutable snapshot; do not follow links.
    let mut cursor = root.to_path_buf();
    for component in Path::new(name).components() {
        cursor.push(component.as_os_str());
        if std::fs::symlink_metadata(&cursor)?.file_type().is_symlink() {
            return reject("release contains a symlink");
        }
    }
    if !path.is_file() {
        return reject("release entry is not a regular file");
    }
    Ok(path)
}

/// Maximum bytes accepted from one named release file, including sidecars.
#[must_use]
pub fn payload_limit(name: &str) -> u64 {
    match name {
        "controller.oci.tar" => crate::oci::MAX_OCI_BYTES,
        "apsides-controller" => MAX_BINARY,
        _ => MAX_DOCUMENT,
    }
}

/// Validate immutable payload integrity. This does not confer signature trust.
///
/// # Errors
/// Rejects malformed, missing, altered, or inconsistent release payloads.
pub fn read_release(root: &Path) -> Result<(ReleaseManifest, CompiledPlan, Vec<u8>)> {
    let bytes = bounded_read(&contained(root, "release.json")?, MAX_DOCUMENT)?;
    let value = json(&bytes, "release.json")?;
    if canonical_bytes(&value)? != bytes {
        return reject("release.json is not canonical JSON");
    }
    let manifest: ReleaseManifest = serde_json::from_value(value)?;
    if manifest.schema_version != "apsides.dev/release/v2" {
        return reject("unsupported release schema");
    }
    if !is_digest(&manifest.ir_digest)
        || !is_digest(&manifest.compiler_digest)
        || !is_digest(&manifest.source.inputs_digest)
        || !is_digest(&manifest.binary_digest)
    {
        return reject("release contains an invalid digest");
    }
    let Some((repository, image_digest)) = manifest.image.reference.rsplit_once('@') else {
        return reject("controller image must use a repository@sha256 digest");
    };
    if repository.is_empty()
        || repository.contains('@')
        || repository
            .bytes()
            .any(|b| !(b.is_ascii_alphanumeric() || b"./:_-".contains(&b)))
        || !is_digest(image_digest)
    {
        return reject("invalid immutable controller image reference");
    }
    if !matches!(
        manifest.image.platform.as_str(),
        "linux/amd64" | "linux/arm64"
    ) {
        return reject("unsupported controller architecture");
    }
    if !manifest
        .source
        .repository
        .starts_with("https://github.com/")
        || manifest.source.repository.len() > 256
        || !matches!(manifest.source.commit.len(), 40 | 64)
        || !manifest
            .source
            .commit
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    {
        return reject("release source must identify a GitHub repository and exact commit");
    }
    for name in [
        "ir.json",
        "plan.json",
        "source-map.json",
        "build-inputs.json",
        "sbom.json",
        "compatibility.json",
        "graphs.json",
        "test-plan.json",
        "capabilities.json",
        "rbac.json",
        "ir-source-map.json",
        "surface.json",
        "apsides-controller",
        "controller.oci.tar",
    ] {
        if !manifest.files.contains_key(name) {
            return reject(format!("release missing required payload {name}"));
        }
    }
    if manifest.files.len() > 128 {
        return reject("release has too many payload files");
    }
    for (name, expected) in &manifest.files {
        if name == "release.json" || !is_digest(expected) {
            return reject("invalid or self-referential release file digest");
        }
        let actual = bounded_read(&contained(root, name)?, payload_limit(name))?;
        if raw_digest(&actual) != *expected {
            return reject(format!("release payload digest mismatch: {name}"));
        }
    }
    validate_binary(root, &manifest)?;
    crate::oci::verify(root, &manifest)?;
    let compiled = validate_compilation(root, &manifest)?;
    Ok((manifest, compiled, bytes))
}

fn validate_compilation(root: &Path, manifest: &ReleaseManifest) -> Result<CompiledPlan> {
    let ir = bounded_read(&contained(root, "ir.json")?, MAX_DOCUMENT)?;
    if manifest.mode == ReleaseMode::Production
        && json(&ir, "ir.json")?.get("testOnly") != Some(&Value::Bool(false))
    {
        return reject("production IR must explicitly contain testOnly:false");
    }
    let compiled = parse_and_validate(
        std::str::from_utf8(&ir).map_err(|_| crate::Error::Rejected("IR is not UTF-8".into()))?,
    )?;
    if compiled.ir_digest != manifest.ir_digest {
        return reject("release IR identity mismatch");
    }
    let plan = json(
        &bounded_read(&contained(root, "plan.json")?, MAX_DOCUMENT)?,
        "plan.json",
    )?;
    if serde_json::to_value(&compiled)? != plan {
        return reject("release plan differs from trusted compiler output");
    }
    for (name, expected) in compiler_core::review_documents(&compiled) {
        let actual = json(&bounded_read(&contained(root, name)?, MAX_DOCUMENT)?, name)?;
        if actual != expected {
            return reject(format!(
                "release review document differs from trusted derivation: {name}"
            ));
        }
        // `surface.json`'s recorded manifest digest binds `aps deploy`'s
        // independent surface recomputation (see
        // `commands::fleet::protected::surface::verify_surface_binding`). The value
        // check above alone is not enough: it compares parsed JSON, so a
        // re-signed release whose `surface.json` bytes are semantically
        // equal but not the canonical encoding `aps compile` writes (e.g.
        // pretty-printed) would still pass it, yet its recorded digest
        // would then differ from `compiler_core::digest`'s canonical-bytes
        // recomputation. Require the recorded digest to equal the exact
        // canonical-bytes digest so that gap cannot exist.
        if name == "surface.json" {
            let canonical_digest = digest(&expected)?;
            if manifest.files.get(name) != Some(&canonical_digest) {
                return reject("release surface.json is not canonical JSON");
            }
        }
    }
    let test_plan = json(
        &bounded_read(&contained(root, "test-plan.json")?, MAX_DOCUMENT)?,
        "test-plan.json",
    )?;
    if test_plan != serde_json::to_value(&compiled.test_plan)? {
        return reject("release reactor test plan differs from trusted derivation");
    }
    let inputs = json(
        &bounded_read(&contained(root, "build-inputs.json")?, MAX_DOCUMENT)?,
        "build-inputs.json",
    )?;
    if digest(&inputs)? != manifest.source.inputs_digest {
        return reject("declared build inputs digest mismatch");
    }
    crate::validate_compiler_closure(&inputs, &manifest.compiler_digest)?;
    Ok(compiled)
}

fn validate_binary(root: &Path, manifest: &ReleaseManifest) -> Result<()> {
    if manifest.files.get("apsides-controller") != Some(&manifest.binary_digest) {
        return reject("native controller identity differs from the release binary digest");
    }
    let binary = bounded_read(&contained(root, "apsides-controller")?, MAX_BINARY)?;
    validate_controller_binary(&binary, &manifest.image.platform)
}

/// Check that `binary` is a 64-bit little-endian Linux ELF executable for
/// `platform` (`linux/amd64` or `linux/arm64`).
///
/// # Errors
/// Rejects an unsupported platform and any binary that is not an ELF image
/// for that platform's machine.
pub fn validate_controller_binary(binary: &[u8], platform: &str) -> Result<()> {
    let machine = match platform {
        "linux/amd64" => 62_u16,
        "linux/arm64" => 183_u16,
        _ => return reject("unsupported controller architecture"),
    };
    if binary.len() < 64
        || !binary.starts_with(b"\x7fELF\x02\x01")
        || binary.get(18..20) != Some(machine.to_le_bytes().as_slice())
    {
        return reject(
            "native controller is not a Linux ELF binary for the declared image architecture",
        );
    }
    Ok(())
}
