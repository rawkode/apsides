//! Sign the drill's actual QA compilation with an ephemeral local Sigstore
//! instance. The empty base layer and ELF header test metadata only.
use crate::Result;
use compiler_core::{canonical_bytes, digest};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{collections::BTreeMap, fs, path::Path};
use test_sigstore::{Authority, Workload};

#[path = "../../../../../../release/tests/support/closure.rs"]
mod closure;

const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const LAYER: &str = "application/vnd.oci.image.layer.v1.tar";

fn hash(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

fn descriptor(media: &str, bytes: &[u8]) -> Value {
    json!({"mediaType":media, "digest":hash(bytes), "size":bytes.len()})
}

fn tar(files: &[(String, &[u8])]) -> Result<Vec<u8>> {
    let mut writer = tar::Builder::new(Vec::new());
    for (name, bytes) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len().try_into()?);
        header.set_mode(0o755);
        if bytes.is_empty() {
            header.set_entry_type(tar::EntryType::Directory);
        }
        header.set_cksum();
        writer.append_data(&mut header, name, *bytes)?;
    }
    Ok(writer.into_inner()?)
}

fn runtime(base: &[u8]) -> Result<Value> {
    let config = canonical_bytes(&json!({
        "architecture":"arm64","os":"linux","config":{},
        "rootfs":{"type":"layers","diff_ids":[hash(base)]}
    }))?;
    let manifest = canonical_bytes(&json!({
        "schemaVersion":2, "mediaType":MANIFEST, "config":descriptor(CONFIG,&config),
        "layers":[descriptor(LAYER,base)]
    }))?;
    let mut entry = descriptor(MANIFEST, &manifest);
    entry["platform"] = json!({"os":"linux","architecture":"arm64"});
    let index = canonical_bytes(&json!({
        "schemaVersion":2, "mediaType":"application/vnd.oci.image.index.v1+json","manifests":[entry]
    }))?;
    Ok(json!({
        "baseImage":{"reference":format!("lab.invalid/runtime@{}",hash(&index)),"platform":"linux/arm64"},
        "indexJson":String::from_utf8(index)?, "manifestJson":String::from_utf8(manifest)?,
        "configJson":String::from_utf8(config)?
    }))
}

fn image(root: &Path, base: &[u8], binary: &[u8], ir: &str) -> Result<String> {
    let layer = tar(&[
        ("usr".into(), b""),
        ("usr/local".into(), b""),
        ("usr/local/bin".into(), b""),
        ("usr/local/bin/apsides-controller".into(), binary),
    ])?;
    let config = canonical_bytes(&json!({
        "architecture":"arm64","os":"linux",
        "config":release::controller_runtime_config(&json!({"config":{}}),ir)?,
        "rootfs":{"type":"layers","diff_ids":[hash(base),hash(&layer)]}
    }))?;
    let manifest = canonical_bytes(&json!({
        "schemaVersion":2,"mediaType":MANIFEST,"config":descriptor(CONFIG,&config),
        "layers":[descriptor(LAYER,base),descriptor(LAYER,&layer)]
    }))?;
    let index =
        canonical_bytes(&json!({"schemaVersion":2,"manifests":[descriptor(MANIFEST,&manifest)]}))?;
    let mut files = vec![
        (
            "oci-layout".into(),
            br#"{"imageLayoutVersion":"1.0.0"}"#.as_slice(),
        ),
        ("index.json".into(), index.as_slice()),
    ];
    for blob in [base, &layer, &config, &manifest] {
        files.push((format!("blobs/sha256/{:x}", Sha256::digest(blob)), blob));
    }
    fs::write(root.join("controller.oci.tar"), tar(&files)?)?;
    Ok(hash(&manifest))
}

fn assemble(folder: &Path, name: &str, signer: &Authority, actor: &Workload) -> Result<String> {
    let root = folder.join(name);
    fs::create_dir(&root)?;
    let artifact = folder.join("artifact");
    let plan = compiler_core::parse_and_validate(&fs::read_to_string(artifact.join("ir.json"))?)?;
    for file in [
        "ir.json",
        "plan.json",
        "graphs.json",
        "compatibility.json",
        "test-plan.json",
        "surface.json",
        "ir-source-map.json",
        "capabilities.json",
        "rbac.json",
    ] {
        fs::copy(artifact.join(file), root.join(file))?;
    }
    fs::copy(
        artifact.join("source/source-map.json"),
        root.join("source-map.json"),
    )?;
    fs::write(
        root.join("sbom.json"),
        canonical_bytes(&json!({"test":name}))?,
    )?;
    let mut binary = [0_u8; 64];
    binary[..6].copy_from_slice(b"\x7fELF\x02\x01");
    binary[18] = 183;
    fs::write(root.join("apsides-controller"), binary)?;
    let base = tar(&[])?;
    let (mut inputs, compiler) = closure::inputs(vec![], &runtime(&base)?)?;
    let build: Value =
        serde_json::from_slice(&fs::read(artifact.join("source/build-inputs.json"))?)?;
    for field in ["schemaVersion", "entry", "virtualRoot", "inputs", "lock"] {
        inputs[field] = build[field].clone();
    }
    fs::write(root.join("build-inputs.json"), canonical_bytes(&inputs)?)?;
    let image_digest = image(&root, &base, &binary, &plan.ir_digest)?;
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(&root)? {
        let path = entry?.path();
        files.insert(
            path.file_name()
                .and_then(|n| n.to_str())
                .ok_or("payload name missing")?
                .to_owned(),
            hash(&fs::read(path)?),
        );
    }
    let manifest = json!({
        "schemaVersion":"apsides.dev/release/v2","mode":"production","irDigest":plan.ir_digest,
        "image":{"reference":format!("lab.invalid/controller@{image_digest}"),"platform":"linux/arm64"},
        "source":{"repository":actor.repository,"commit":actor.commit,"inputsDigest":digest(&inputs)?},
        "compilerDigest":compiler,"binaryDigest":hash(&binary),"files":files,
    });
    fs::write(root.join("release.json"), canonical_bytes(&manifest)?)?;
    signer.sign_release(actor, &root)?;
    Ok(compiler)
}

pub(super) async fn seal(folder: &Path) -> Result<()> {
    let signer = Authority::new()?;
    let actor = Workload::github("https://github.com/example/shop", &"1".repeat(40));
    let compiler = assemble(folder, "release", &signer, &actor)?;
    assert_eq!(compiler, assemble(folder, "alternate", &signer, &actor)?);
    let trust: release::TrustPolicy = serde_json::from_value(json!({
        "schemaVersion":"apsides.dev/trust/v2", "repository":actor.repository,
        "approvedCompilerDigests":[compiler], "signature":actor.signature_policy(&signer.trusted_root()?)
    }))?;
    let verified = release::verify_candidate(&folder.join("release"), &trust).await?;
    fs::write(folder.join("trust.json"), canonical_bytes(&trust)?)?;
    fs::write(
        folder.join("pins.json"),
        canonical_bytes(&json!({
            "releaseDigest":verified.release_digest(), "trustPolicyDigest":verified.trust_policy_digest(),
        }))?,
    )?;
    Ok(())
}
