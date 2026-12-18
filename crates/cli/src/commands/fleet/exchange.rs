//! A single authenticated provider request. No ambient client, proxy,
//! platform trust anchors, redirects, retries or detached connection task.
use super::{bytes, now};
use crate::Result;
use fleet::identity::{Grant, Policy};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::{
    Request, StatusCode,
    body::{Body as _, Bytes, Incoming},
    client::conn::http1,
    header,
};
use hyper_util::rt::TokioIo;
use sha2::{Digest as _, Sha256};
use std::{net::SocketAddr, path::Path, sync::Arc, time::Duration};
use tokio::{net::TcpStream, time::timeout};
use tokio_rustls::{
    TlsConnector,
    rustls::{self, pki_types::ServerName},
};
use url::{Position, Url};

#[cfg(test)]
pub(super) mod tests;

const RESPONSE_LIMIT: usize = 16 * 1024;
const DEADLINE: Duration = Duration::from_secs(10);

/// The provider CA pin covers the exact protected PEM file, as in discovery.
/// An explicitly empty store prevents fallback to system trust anchors.
fn connector(ca: &Path, expected: &str) -> Result<TlsConnector> {
    let raw = bytes(ca, 64 * 1024).map_err(|_| "cannot read provider CA")?;
    if format!("sha256:{:x}", Sha256::digest(&raw)) != expected {
        return Err("provider CA pin mismatch".into());
    }
    let roots = pem::parse_many(&raw).map_err(|_| "invalid provider CA")?;
    let [ca] = roots.as_slice() else {
        return Err("expected one provider CA certificate".into());
    };
    if ca.tag() != "CERTIFICATE" {
        return Err("expected a provider CA certificate".into());
    }
    let mut trust = rustls::RootCertStore::empty();
    trust
        .add(ca.contents().into())
        .map_err(|_| "invalid provider trust anchor")?;
    let provider = rustls::crypto::ring::default_provider();
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|_| "cannot configure provider TLS")?
        .with_root_certificates(trust)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsConnector::from(Arc::new(config)))
}

async fn resolve(host: &str, port: u16) -> Result<SocketAddr> {
    // Test DNS changes the dial address only. The original authority, SNI
    // and certificate verification are exercised on every test connection.
    #[cfg(test)]
    if matches!(host, "issuer.exchange.invalid" | "wrong.exchange.invalid") {
        return Ok(SocketAddr::from(([127, 0, 0, 1], port)));
    }
    tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| "provider DNS lookup failed")?
        .next()
        .ok_or_else(|| "provider address unavailable".into())
}

async fn response(reply: hyper::Response<Incoming>) -> Result<Bytes> {
    let mut types = reply.headers().get_all(header::CONTENT_TYPE).iter();
    let json = types
        .next()
        .and_then(|value| value.to_str().ok())
        .is_some_and(|mime| {
            mime.eq_ignore_ascii_case("application/json")
                || mime.eq_ignore_ascii_case("application/json; charset=utf-8")
        });
    if reply.status() != StatusCode::OK
        || !json
        || types.next().is_some()
        || reply.headers().contains_key(header::CONTENT_ENCODING)
        || reply.body().size_hint().lower() > RESPONSE_LIMIT as u64
    {
        return Err("provider rejected exchange or returned unexpected metadata".into());
    }
    let body = Limited::new(reply.into_body(), RESPONSE_LIMIT)
        .collect()
        .await
        .map_err(|_| "invalid or oversized provider response")?;
    if body.trailers().is_some() {
        return Err("unexpected provider trailers".into());
    }
    Ok(body.to_bytes())
}

async fn post(
    url: &Url,
    connector: TlsConnector,
    body: &[u8],
    authorize: impl FnOnce() -> Result<()>,
) -> Result<Bytes> {
    let host = url.domain().ok_or("missing provider hostname")?;
    let sni = ServerName::try_from(host.to_owned()).map_err(|_| "invalid provider hostname")?;
    let address = resolve(host, url.port().unwrap_or(443)).await?;
    let socket = TcpStream::connect(address)
        .await
        .map_err(|_| "cannot connect to provider")?;
    let tls = connector
        .connect(sni, socket)
        .await
        .map_err(|_| "provider TLS authentication failed")?;
    let (mut sender, connection) = http1::Builder::new()
        .max_headers(32)
        .max_buf_size(RESPONSE_LIMIT)
        .handshake(TokioIo::new(tls))
        .await
        .map_err(|_| "provider HTTP handshake failed")?;
    let request = Request::post(url.path())
        .header(
            header::HOST,
            &url[Position::BeforeHost..Position::AfterPort],
        )
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONNECTION, "close")
        .body(Full::new(Bytes::copy_from_slice(body)))
        .map_err(|_| "cannot construct provider request")?;
    let send = async {
        // DNS, TLS and HTTP setup may outlive the signed reservation.
        authorize()?;
        let reply = sender
            .send_request(request)
            .await
            .map_err(|_| "provider exchange interrupted")?;
        response(reply).await
    };
    tokio::pin!(send);
    // Poll both halves in this task so cancellation closes the socket too.
    tokio::select! {
        result = &mut send => result,
        closed = connection => {
            closed.map_err(|_| "provider connection failed")?;
            send.await
        }
    }
}

pub(super) async fn grant(
    policy: &Policy,
    ca: &Path,
    token_file: &Path,
    executor: &str,
    authorize: impl FnOnce() -> Result<()>,
) -> Result<Grant> {
    let pem = connector(ca, &policy.provider_ca_sha256)?;
    let bytes = bytes(token_file, 32 * 1024 + 2).map_err(|_| "cannot read provider ID token")?;
    let token = std::str::from_utf8(&bytes).map_err(|_| "invalid provider ID token")?;
    let token = token
        .strip_suffix("\r\n")
        .or_else(|| token.strip_suffix('\n'))
        .unwrap_or(token);
    let exchange = policy
        .begin(token, now()?.try_into()?)
        .map_err(|_| "identity verification failed")?;
    let actor = exchange.actor();
    if executor != format!("github-{}-{}", actor.run_id, actor.run_attempt) {
        return Err("OIDC executor differs from reserved run".into());
    }
    let url = Url::parse(&policy.provider_url).map_err(|_| "invalid provider endpoint")?;
    let reply = timeout(DEADLINE, post(&url, pem, exchange.body(), authorize))
        .await
        .map_err(|_| "provider exchange timed out")??;
    exchange
        .finish(&reply, now()?.try_into()?)
        .map_err(|_| "invalid or expired provider grant".into())
}
