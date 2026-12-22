//! Dedicated mTLS endpoint. Do not log admission bodies, tokens or client
//! errors. A malformed review or unavailable guard must fail admission.
use super::super::bytes;
use super::{Admission, Result, Settings, Value, field};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde_json::json;
use std::{convert::Infallible, path::Path, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::Semaphore, time::timeout};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        RootCertStore, ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
        server::WebPkiClientVerifier,
    },
};

const LIMIT: usize = 2 * 1024 * 1024;
const CONNECTION_TIME: Duration = Duration::from_secs(5);
const MAX_CONNECTIONS: usize = 32;

fn certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let mut result = Vec::new();
    for p in pem::parse_many(bytes(path, 64 * 1024)?)? {
        if p.tag() != "CERTIFICATE" {
            return Err("expected a PEM certificate chain".into());
        }
        result.push(CertificateDer::from(p.into_contents()));
    }
    if result.is_empty() {
        return Err("empty certificate chain".into());
    }
    Ok(result)
}

fn tls(config: &Settings) -> Result<TlsAcceptor> {
    let mut roots = RootCertStore::empty();
    for cert in certificates(&config.client_ca)? {
        roots.add(cert)?;
    }
    let clients = WebPkiClientVerifier::builder(Arc::new(roots)).build()?;
    let key = pem::parse(bytes(&config.private_key, 32 * 1024)?)?;
    if key.tag() != "PRIVATE KEY" {
        return Err("expected a PKCS#8 webhook key".into());
    }
    let server = ServerConfig::builder()
        .with_client_cert_verifier(clients)
        .with_single_cert(
            certificates(&config.certificate)?,
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.into_contents())),
        )?;
    Ok(TlsAcceptor::from(Arc::new(server)))
}

fn reply(uid: &str, allowed: bool) -> Value {
    let mut answer = json!({"uid":uid, "allowed":allowed});
    if !allowed {
        answer["status"] = json!({"code":403,"reason":"Forbidden","message":"Apsides profile admission held this operation"});
    }
    json!({"apiVersion":"admission.k8s.io/v1","kind":"AdmissionReview","response":answer})
}

async fn review(request: Request<Incoming>, server: &Admission) -> Result<Response<Full<Bytes>>> {
    if request.method() != Method::POST
        // kube-apiserver appends its own timeout query parameter.
        || request.uri().path() != "/validate"
        || request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            != Some("application/json")
        || request.headers().contains_key(header::CONTENT_ENCODING)
    {
        return Err("unexpected webhook request".into());
    }
    let body = Limited::new(request.into_body(), LIMIT).collect().await?;
    if body.trailers().is_some() {
        return Err("unexpected trailers".into());
    }
    let raw = body.to_bytes();
    let value = compiler_core::parse_bounded(std::str::from_utf8(&raw)?, LIMIT, "AdmissionReview")?;
    if value["apiVersion"] != "admission.k8s.io/v1" || value["kind"] != "AdmissionReview" {
        return Err("expected a v1 AdmissionReview".into());
    }
    let req = &value["request"];
    let uid = field(req, "uid")?;
    if uid.len() > 128 || !uid.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
        return Err("invalid admission request UID".into());
    }
    let allowed = server.authorize(req).await.is_ok();
    eprintln!(
        "{}",
        json!({"event":"profile.admission","requestUid":uid,"allowed":allowed})
    );
    let encoded = serde_json::to_vec(&reply(uid, allowed))?;
    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Full::new(Bytes::from(encoded)))?)
}

async fn handle(
    request: Request<Incoming>,
    server: Arc<Admission>,
) -> std::result::Result<Response<Full<Bytes>>, Infallible> {
    Ok(review(request, &server).await.unwrap_or_else(|_| {
        eprintln!("malformed admission request");
        let mut response = Response::new(Full::new(Bytes::new()));
        *response.status_mut() = StatusCode::BAD_REQUEST;
        response
    }))
}

pub(super) async fn serve(server: Admission) -> Result<()> {
    let acceptor = tls(&server.config)?;
    let listener = TcpListener::bind(server.config.listen).await?;
    let admission = Arc::new(server);
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let slot = slots.clone().acquire_owned().await?;
        let (socket, _) = listener.accept().await?;
        let tls = acceptor.clone();
        let server = admission.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let _ = timeout(CONNECTION_TIME, async {
                if let Ok(stream) = tls.accept(socket).await {
                    let _ = http1::Builder::new()
                        .keep_alive(false)
                        .max_headers(32)
                        .max_buf_size(32 * 1024)
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(move |req| handle(req, server.clone())),
                        )
                        .await;
                }
            })
            .await;
        });
    }
}
