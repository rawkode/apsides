//! One independently authorized, one-use local provider. The test-only
//! issuer creates exactly one JWT. Replaying it must fail.
use super::{issuer, now};
use crate::Result;
use fleet::identity::Policy;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{
    io::Write as _,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tempfile::NamedTempFile;
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{self, pki_types::PrivatePkcs8KeyDer},
};

#[derive(Clone, Copy)]
pub(super) enum Reply {
    Grant,
    Redirect,
    WrongScope,
    WrongType,
    Large,
    Chunked,
    Stall,
}

pub(in crate::commands::fleet) struct Provider {
    pub policy: Policy,
    pub ca: NamedTempFile,
    pub jwt: NamedTempFile,
    pub calls: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn tls() -> Result<(TlsAcceptor, NamedTempFile, String)> {
    let ca_key = KeyPair::generate()?;
    let mut ca = CertificateParams::new(Vec::<String>::new())?;
    ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    let pem = ca.self_signed(&ca_key)?.pem();
    let mut file = NamedTempFile::new()?;
    file.write_all(pem.as_bytes())?;
    let pin = format!("sha256:{:x}", Sha256::digest(pem.as_bytes()));
    let leaf_key = KeyPair::generate()?;
    let leaf = CertificateParams::new(vec!["issuer.exchange.invalid".to_owned()])?
        .signed_by(&leaf_key, &Issuer::new(ca, ca_key))?;
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(
        vec![leaf.der().clone()],
        PrivatePkcs8KeyDer::from(leaf_key.serialize_der()).into(),
    )?;
    Ok((TlsAcceptor::from(Arc::new(config)), file, pin))
}

impl Provider {
    pub(super) async fn start(mode: Reply, bearer: String) -> Result<Self> {
        Self::serve(mode, bearer, None).await
    }

    pub(in crate::commands::fleet) async fn deployment(
        bearer: String,
        attempt: &str,
    ) -> Result<Self> {
        Self::serve(Reply::Grant, bearer, Some(attempt)).await
    }

    async fn serve(mode: Reply, bearer: String, deploy_attempt: Option<&str>) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let authority = format!("issuer.exchange.invalid:{}", listener.local_addr()?.port());
        let (acceptor, ca, pin) = tls()?;
        let (policy, jwt) = issuer::issue(
            &format!("https://{authority}/v1/exchange"),
            &pin,
            deploy_attempt,
        )?;
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let protected = policy.clone();
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let Ok(tls) = acceptor.accept(socket).await else {
                    continue;
                };
                let service = service_fn(|request| {
                    let number = count.fetch_add(1, Ordering::SeqCst);
                    issue(&protected, &authority, &bearer, number, mode, request)
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(tls), service)
                    .await;
            }
        });
        Ok(Self {
            policy,
            ca,
            jwt,
            calls,
            task,
        })
    }
}

async fn issue(
    policy: &Policy,
    authority: &str,
    bearer: &str,
    number: usize,
    mode: Reply,
    request: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    if number != 0
        || request.method() != "POST"
        || request.uri() != "/v1/exchange"
        || request
            .headers()
            .get(header::HOST)
            .and_then(|s| s.to_str().ok())
            != Some(authority)
        || request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|s| s.to_str().ok())
            != Some("application/json")
        || request.headers().contains_key(header::AUTHORIZATION)
    {
        return Ok(Response::builder()
            .status(403)
            .body(Full::from(bearer.to_owned()))?);
    }
    let bytes = Limited::new(request.into_body(), 64 * 1024)
        .collect()
        .await?
        .to_bytes();
    let data: Value = serde_json::from_slice(&bytes)?;
    let time = u64::try_from(now()?)?;
    let verified = policy.begin(data["subjectToken"].as_str().ok_or("missing JWT")?, time)?;
    let expected: Value = serde_json::from_slice(verified.body())?;
    for field in ["schemaVersion", "actor", "scope", "audience", "expiresAt"] {
        if data[field] != expected[field] {
            return Err("unexpected provider request".into());
        }
    }
    let digest = compiler_core::digest(&(
        "apsides.dev/provider-exchange/v1",
        &data["actor"],
        &data["scope"],
        &data["audience"],
        &data["nonce"],
        &data["issuedAt"],
        &data["expiresAt"],
    ))?;
    if data["bindingDigest"] != digest
        || data["issuedAt"]
            .as_u64()
            .is_none_or(|t| t > time || time - t > 10)
    {
        return Err("provider binding mismatch".into());
    }
    let mut reply = json!({
        "schemaVersion":1, "scope":data["scope"], "nonce":data["nonce"],
        "bindingDigest":digest, "tokenType":"Bearer", "accessToken":bearer,
        "issuedAt":time, "expiresAt":time+60,
    });
    let mut headers = Response::builder();
    match mode {
        Reply::Redirect => {
            headers = headers
                .status(307)
                .header(header::LOCATION, &policy.provider_url);
        }
        Reply::WrongScope => reply["scope"]["purpose"] = json!("deploy"),
        Reply::Chunked => headers = headers.header(header::TRANSFER_ENCODING, "chunked"),
        Reply::Stall => std::future::pending::<()>().await,
        _ => {}
    }
    let mut encoded = serde_json::to_vec(&reply)?;
    if matches!(mode, Reply::Large | Reply::Chunked) {
        encoded.resize(16_385, b' ');
    }
    let mime = if matches!(mode, Reply::WrongType) {
        "text/plain"
    } else {
        "application/json"
    };
    Ok(headers
        .header(header::CONTENT_TYPE, mime)
        .body(Full::from(encoded))?)
}
