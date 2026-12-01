//! Getting the controller image to the cluster.
//!
//! A kind cluster's nodes receive the OCI archive directly, imported into
//! each node's containerd under a local repository, so nothing is pushed.
//! Any other cluster pulls from the registry repository `--image` names:
//! the archive is loaded into the container engine, pushed there, and
//! referenced by the digest the registry reports.
//!
//! The container engine is podman when it is on `PATH` and Docker otherwise;
//! `APSIDES_CONTAINER_ENGINE` chooses. kind is told the same engine.

use crate::Result;
use container::Engine;
use std::{
    path::Path,
    process::{Command, Stdio},
};

/// How the image reaches the cluster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transport {
    /// Import into every node of the named kind cluster.
    Kind { cluster: String },
    /// Push to a registry repository.
    Push { repository: String },
}

impl Transport {
    /// Choose how the image reaches the cluster selected by the kubeconfig
    /// context `context`: an explicit `--image` repository wins, then a
    /// `kind-<name>` context.
    ///
    /// # Errors
    /// Fails when `repository` is not a plain repository name, or when
    /// neither applies.
    pub fn choose(context: Option<&str>, repository: Option<&str>) -> Result<Self> {
        if let Some(repository) = repository {
            validate_repository(repository)?;
            return Ok(Self::Push {
                repository: repository.to_owned(),
            });
        }
        match context.and_then(|context| context.strip_prefix("kind-")) {
            Some(cluster) if !cluster.is_empty() => Ok(Self::Kind {
                cluster: cluster.to_owned(),
            }),
            _ => Err(format!(
                "the current kubeconfig context {} is not a kind cluster, so its nodes cannot \
                 receive the controller image directly; pass --image <repository> naming a \
                 registry repository the cluster can pull from",
                context.map_or_else(|| "(none)".to_owned(), |context| format!("{context:?}"))
            )
            .into()),
        }
    }

    /// The repository the image is referenced under, before its digest.
    #[must_use]
    pub fn repository(&self, domain: &str) -> String {
        match self {
            Self::Kind { .. } => format!("localhost/apsides/{domain}"),
            Self::Push { repository } => repository.clone(),
        }
    }

    /// Short name for the report.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Kind { .. } => "kind",
            Self::Push { .. } => "push",
        }
    }
}

/// A repository is a registry path without a tag or digest.
fn validate_repository(repository: &str) -> Result<()> {
    let last = repository.rsplit('/').next().unwrap_or_default();
    if repository.is_empty()
        || last.is_empty()
        || last.contains(':')
        || repository.contains('@')
        || repository
            .bytes()
            .any(|byte| !(byte.is_ascii_alphanumeric() || b"./:_-".contains(&byte)))
        || repository.bytes().any(|byte| byte.is_ascii_uppercase())
    {
        return Err(format!(
            "--image {repository:?} must be a lowercase registry repository without a tag or \
             digest, such as registry.example.com/team/controller"
        )
        .into());
    }
    Ok(())
}

/// Move the image in `archive` to where the cluster runs it, returning the
/// digest reference the `Deployment` names.
///
/// # Errors
/// Fails when the container engine or kind fails, or reports output this
/// cannot read.
pub fn deliver(
    transport: &Transport,
    domain: &str,
    archive: &Path,
    image_digest: &str,
    platform: &str,
) -> Result<String> {
    let engine = Engine::current()?;
    let repository = transport.repository(domain);
    match transport {
        Transport::Kind { cluster } => {
            for node in kind_nodes(engine, cluster)? {
                import(engine, &node, archive, &repository, platform)?;
            }
            Ok(format!("{repository}@{image_digest}"))
        }
        Transport::Push { .. } => push(engine, archive, &repository, image_digest),
    }
}

fn kind_nodes(engine: Engine, cluster: &str) -> Result<Vec<String>> {
    let stdout = run(
        Command::new("kind")
            .env("KIND_EXPERIMENTAL_PROVIDER", engine.program())
            .args(["get", "nodes", "--name", cluster]),
        "kind get nodes",
    )?;
    let nodes: Vec<String> = stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    if nodes.is_empty() {
        return Err(format!(
            "kind reports no nodes for cluster {cluster:?} on {}; is the current context's \
             cluster running on this engine? Set APSIDES_CONTAINER_ENGINE to the engine kind \
             created it with",
            engine.program()
        )
        .into());
    }
    Ok(nodes)
}

/// Import the archive into `node`'s containerd. The archive names no image,
/// so containerd records it as `{repository}@{manifest digest}`.
fn import(
    engine: Engine,
    node: &str,
    archive: &Path,
    repository: &str,
    platform: &str,
) -> Result<()> {
    let file = std::fs::File::open(archive)?;
    run(
        Command::new(engine.program())
            .args([
                "exec",
                "-i",
                node,
                "ctr",
                "-n",
                "k8s.io",
                "images",
                "import",
                "--digests",
                "--platform",
                platform,
                "--base-name",
                repository,
                "-",
            ])
            .stdin(file),
        "importing the controller image into the kind node",
    )?;
    Ok(())
}

/// Load the archive into the engine, tag and push it, and return the pushed
/// digest reference.
fn push(engine: Engine, archive: &Path, repository: &str, image_digest: &str) -> Result<String> {
    let loaded = run(
        Command::new(engine.program())
            .arg("load")
            .arg("--input")
            .arg(archive),
        "loading the controller image",
    )?;
    let id = loaded_id(&loaded).ok_or_else(|| {
        format!(
            "{} load reported no image ID: {}",
            engine.program(),
            loaded.trim()
        )
    })?;
    let tag = format!(
        "{repository}:apsides-{}",
        image_digest
            .trim_start_matches("sha256:")
            .get(..12)
            .unwrap_or_default()
    );
    run(
        Command::new(engine.program()).args(["tag", id, &tag]),
        "tagging the controller image",
    )?;
    let pushed = match engine {
        Engine::Podman => {
            let directory = tempfile::tempdir()?;
            let digest_file = directory.path().join("digest");
            run(
                Command::new(engine.program())
                    .arg("push")
                    .arg("--digestfile")
                    .arg(&digest_file)
                    .arg(&tag),
                "pushing the controller image",
            )?;
            std::fs::read_to_string(digest_file)?.trim().to_owned()
        }
        Engine::Docker => {
            let output = run(
                Command::new(engine.program()).args(["push", &tag]),
                "pushing the controller image",
            )?;
            output
                .lines()
                .filter_map(|line| line.split_once("digest: ").map(|(_, rest)| rest))
                .find_map(first_digest)
                .unwrap_or_default()
                .to_owned()
        }
    };
    if !super::build::is_digest(&pushed) {
        return Err(format!("{} push reported no image digest", engine.program()).into());
    }
    Ok(format!("{repository}@{pushed}"))
}

/// The image ID an engine's `load` reported: a `sha256:` digest, or a bare
/// 64-character hexadecimal ID.
fn loaded_id(text: &str) -> Option<&str> {
    first_digest(text).or_else(|| {
        text.split(|character: char| !character.is_ascii_hexdigit())
            .find(|word| word.len() == 64)
    })
}

/// The first `sha256:<64 hex>` in `text`.
fn first_digest(text: &str) -> Option<&str> {
    text.match_indices("sha256:").find_map(|(start, _)| {
        let candidate = text.get(start..start + 71)?;
        super::build::is_digest(candidate).then_some(candidate)
    })
}

/// Run `command`, returning its stdout, or an error naming `what` with its
/// stderr.
fn run(command: &mut Command, what: &str) -> Result<String> {
    let output = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| {
            format!(
                "{what} failed: cannot run {}: {error}",
                command.get_program().to_string_lossy()
            )
        })?;
    if !output.status.success() {
        return Err(format!(
            "{what} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error + Send + Sync>>;

    #[test]
    fn a_kind_context_imports_into_its_cluster() -> TestResult {
        let transport = Transport::choose(Some("kind-apsides"), None)?;
        assert_eq!(
            transport,
            Transport::Kind {
                cluster: "apsides".into()
            }
        );
        assert_eq!(transport.repository("events"), "localhost/apsides/events");
        Ok(())
    }

    #[test]
    fn an_explicit_repository_wins_over_kind() -> TestResult {
        let transport = Transport::choose(Some("kind-apsides"), Some("ghcr.io/team/events"))?;
        assert_eq!(transport.repository("events"), "ghcr.io/team/events");
        assert_eq!(
            Transport::choose(Some("prod"), Some("registry.example:5000/events"))?.name(),
            "push"
        );
        Ok(())
    }

    #[test]
    fn another_cluster_needs_a_repository() {
        for context in [Some("prod"), Some("kind-"), None] {
            let error = Transport::choose(context, None)
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
            assert!(error.contains("pass --image <repository>"), "{error}");
        }
    }

    #[test]
    fn a_repository_carries_no_tag_or_digest() {
        for repository in [
            "ghcr.io/team/events:latest",
            "ghcr.io/team/events@sha256:00",
            "GHCR.io/team/events",
            "ghcr.io/team/",
            "ghcr.io/team events",
        ] {
            assert!(validate_repository(repository).is_err(), "{repository}");
        }
        assert!(validate_repository("localhost:5000/events").is_ok());
    }

    #[test]
    fn engine_output_digests_are_found() {
        let digest = format!("sha256:{}", "a".repeat(64));
        assert_eq!(
            first_digest(&format!("Loaded image: {digest}\n")),
            Some(digest.as_str())
        );
        assert_eq!(
            first_digest(&format!("apsides-1: digest: {digest} size: 123")),
            Some(digest.as_str())
        );
        assert_eq!(first_digest("Loaded image: sha256:abc"), None);
        let bare = "b".repeat(64);
        assert_eq!(
            loaded_id(&format!("Loaded image: {bare}\n")),
            Some(bare.as_str())
        );
        assert_eq!(
            loaded_id(&format!("Loaded image ID: {digest}")),
            Some(digest.as_str())
        );
    }
}
