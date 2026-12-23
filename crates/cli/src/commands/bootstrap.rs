//! `aps bootstrap` — what a platform administrator approves before CI deploys.
//!
//! It runs with the administrator's own Kubernetes credentials, never in the
//! deployment job, and only reports unless `--apply` is given.
use crate::{Result, cli, report};
use compiler_core::{CompiledPlan, parse_and_validate, parse_strict};
use kube::{Client, Config};
use platform::{Bootstrap, DeploymentSubject, PlatformClient};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{fs, path::Path, time::Duration};

/// Where a release and a compiled program keep their IR.
const PROGRAMS: [&str; 2] = ["ir.json", "controller/src/ir.json"];

/// # Errors
/// Returns an error if an input is unreadable or invalid, if the endpoint is
/// not authenticated TLS, or if the cluster's state needs explicit recovery.
pub fn command(arguments: &cli::Bootstrap) -> Result<()> {
    platform::install_rustls_ring_provider()?;
    let plan = read_program(&arguments.artifact)?;
    let trust: Value = parse_strict(&fs::read_to_string(&arguments.trust_policy)?)?;
    let _: release::TrustPolicy = serde_json::from_value(trust.clone())?;
    let evidence = fs::read(&arguments.environment_evidence)?;
    if evidence.is_empty() {
        return Err("the environment evidence file is empty".into());
    }
    let environment = format!("sha256:{:x}", Sha256::digest(&evidence));
    let subject = match (&arguments.ci_user, &arguments.ci_group) {
        (Some(user), None) => DeploymentSubject::User(user.clone()),
        (None, Some(group)) => DeploymentSubject::Group(group.clone()),
        _ => return Err("name one of --ci-user and --ci-group".into()),
    };
    let request = Bootstrap {
        plan: &plan,
        trust_policy: &trust,
        subject: &subject,
        node_image_digest: &arguments.node_image_digest,
        environment_digest: &environment,
        certificate_days: arguments.certificate_days,
        image_pull_secrets: arguments.image_pull_secrets.as_deref(),
    };
    let outcome = tokio::runtime::Runtime::new()?.block_on(async {
        let mut config = Config::infer().await?;
        if config.cluster_url.scheme_str() != Some("https") || config.accept_invalid_certs {
            return Err("bootstrap requires an authenticated TLS Kubernetes endpoint".into());
        }
        config.default_retry = false;
        config.connect_timeout = Some(Duration::from_secs(10));
        config.read_timeout = Some(Duration::from_secs(30));
        config.write_timeout = Some(Duration::from_secs(30));
        let cluster = config.cluster_url.to_string();
        let domain = &plan.ir.domain;
        let platform = PlatformClient::new(
            Client::try_from(config)?,
            &domain.control_namespace,
            &domain.namespace,
            &domain.cluster_binding,
        )?;
        let platform = crate::connection::Records::open()
            .await?
            .attach_platform(platform);
        let outcome = platform.bootstrap(&request, arguments.apply).await?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(json!({
            "schemaVersion": "apsides.dev/bootstrap-report/v1",
            "status": if arguments.apply { "applied" } else { "planned" },
            "cluster": cluster,
            "domain": domain.id,
            "report": outcome,
        }))
    })?;
    report::emit(&outcome)
}

fn read_program(artifact: &Path) -> Result<CompiledPlan> {
    let path = PROGRAMS
        .iter()
        .map(|name| artifact.join(name))
        .find(|path| path.is_file())
        .ok_or("the artifact holds no compiled program")?;
    Ok(parse_and_validate(&fs::read_to_string(path)?)?)
}
