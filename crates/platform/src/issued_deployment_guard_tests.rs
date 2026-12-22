//! Exercise both real kube client stacks over loopback TLS. A controlled
//! clock expires authorization while a chosen API reply is outstanding.
use super::{expiration, identity, protected_identity};
use crate::{IssuedDeployment, Result};
use bytes::Bytes;
use http::{Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt as _, Full};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use k8s_openapi::api::core::v1::ConfigMap;
use kube::{Api, Config, api::PostParams};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::PrivatePkcs8KeyDer;
use serde_json::json;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};
use tokio_rustls::TlsAcceptor;

type Test<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const IDENTITY: &str = "/api/v1/namespaces/control/configmaps/apsides-deploy-identity-example";
const SA: &str = "/api/v1/namespaces/control/serviceaccounts/deployer";
const SECRET: &str = "/api/v1/namespaces/control/secrets/binding";
const MINT: &str = "/api/v1/namespaces/control/serviceaccounts/deployer/token";
const UPDATE: &str = "/api/v1/namespaces/workload/configmaps/settings";
const SEQUENCE: [&str; 9] = [
    IDENTITY, IDENTITY, SA, SECRET, MINT, IDENTITY, IDENTITY, IDENTITY, UPDATE,
];

struct Wire {
    paths: Mutex<Vec<String>>,
    checks: AtomicUsize,
    clock: AtomicUsize,
    pause: usize,
    status: StatusCode,
    waiting: Notify,
    release: Notify,
}

impl Wire {
    async fn handle(&self, request: Request<Incoming>) -> Test<Response<Full<Bytes>>> {
        let path = request.uri().path();
        let number = {
            let mut paths = self.paths.lock().map_err(|_| "request lock")?;
            paths.push(path.to_owned());
            paths.len()
        };
        let auth = if number <= 7 {
            "Bearer bootstrap-marker"
        } else {
            "Bearer issued-marker"
        };
        if request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            != Some(auth)
        {
            return Err("unexpected credential on Kubernetes request".into());
        }
        if number == self.pause {
            self.waiting.notify_one();
            self.release.notified().await;
        }
        if self.status != StatusCode::OK {
            return Ok(Response::builder()
                .status(self.status)
                .header(header::LOCATION, "/forbidden-replay")
                .header(header::RETRY_AFTER, "0")
                .body(Full::from("private-response-marker"))?);
        }
        let data = match (request.method(), path) {
            (&Method::GET, IDENTITY) => protected_identity(&identity(None), "identity-uid", "1")?,
            (&Method::GET, SA) => json!({"metadata":{"uid":"service-account-uid"}}),
            (&Method::GET, SECRET) => json!({"metadata":{"uid":"binding-secret-uid"}}),
            (&Method::POST, MINT) => json!({"status":{
                "token":"issued-marker", "expirationTimestamp":expiration(300)?.to_string(),
            }}),
            (&Method::PUT, UPDATE) => json!({"metadata":{"name":"settings"}}),
            _ => return Err("unrecognized fixture API request".into()),
        };
        request.into_body().collect().await?;
        Ok(Response::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::from(serde_json::to_vec(&data)?))?)
    }
}

struct Server {
    config: Config,
    wire: Arc<Wire>,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn new(pause: usize, status: StatusCode) -> Test<Self> {
        crate::install_rustls_ring_provider()?;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let mut config = Config::new(format!("https://{}", listener.local_addr()?).parse()?);
        let ca_key = KeyPair::generate()?;
        let mut ca = CertificateParams::new(Vec::<String>::new())?;
        ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        config.root_cert = Some(vec![ca.self_signed(&ca_key)?.der().to_vec()]);
        config.auth_info.token = Some("bootstrap-marker".into());
        config.default_namespace = "namespace-marker".into();
        config.default_retry = true;
        let private = KeyPair::generate()?;
        let cert = CertificateParams::new(vec!["127.0.0.1".into()])?
            .signed_by(&private, &Issuer::new(ca, ca_key))?;
        let tls = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                PrivatePkcs8KeyDer::from(private.serialize_der()).into(),
            )?;
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        let wire = Arc::new(Wire {
            paths: Mutex::default(),
            checks: AtomicUsize::default(),
            clock: AtomicUsize::new(9),
            pause,
            status,
            waiting: Notify::new(),
            release: Notify::new(),
        });
        let responder = wire.clone();
        let task = tokio::spawn(async move {
            // One connection per request keeps this test service sequential,
            // independent of the two separate kube client connection pools.
            while let Ok((socket, _)) = listener.accept().await {
                let Ok(tls) = acceptor.accept(socket).await else {
                    continue;
                };
                let service = service_fn(|request| responder.handle(request));
                let _ = http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(tls), service)
                    .await;
            }
        });
        Ok(Self { config, wire, task })
    }

    async fn connect(&self) -> Result<IssuedDeployment> {
        let state = self.wire.clone();
        IssuedDeployment::connect_guarded(
            self.config.clone(),
            "control",
            "workload",
            "cluster-a",
            "example",
            move || {
                let current = state.clone();
                async move {
                    tokio::task::yield_now().await;
                    current.checks.fetch_add(1, Ordering::SeqCst);
                    current.clock.load(Ordering::SeqCst) < 10
                }
            },
        )
        .await
    }

    async fn expire_during<T>(
        &self,
        operation: impl Future<Output = Result<T>>,
    ) -> Test<crate::Error> {
        let wait_and_expire = async {
            self.wire.waiting.notified().await;
            self.wire.clock.store(10, Ordering::SeqCst);
            self.wire.release.notify_one();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(operation, wait_and_expire)
        })
        .await?;
        let error = result.err().ok_or("request authorized after expiry")?;
        self.check(self.wire.pause, self.wire.pause + 1)?;
        Ok(error)
    }

    fn check(&self, count: usize, checks: usize) -> Test {
        let paths = self.wire.paths.lock().map_err(|_| "request lock")?;
        assert_eq!(*paths, SEQUENCE[..count]);
        assert_eq!(self.wire.checks.load(Ordering::SeqCst), checks);
        Ok(())
    }
}

async fn inspect_then_write(issued: &IssuedDeployment) -> Result<()> {
    let platform = issued.platform().clone();
    let api = Api::<ConfigMap>::namespaced(platform.client.clone(), "workload");
    platform.load_deployment_identity("example").await?;
    api.replace("settings", &PostParams::default(), &ConfigMap::default())
        .await?;
    Ok(())
}

#[tokio::test]
async fn both_credentials_and_client_clones_are_guarded() -> Test {
    let server = Server::new(0, StatusCode::OK).await?;
    let issued = server.connect().await?;
    assert_eq!(
        issued.platform.client.default_namespace(),
        "namespace-marker"
    );
    assert_eq!(issued.platform.client.valid_until(), &Some(issued.expires));
    inspect_then_write(&issued).await?;
    server.check(9, 9)
}

#[tokio::test]
async fn expiry_during_identity_or_account_lookup_stops_before_token_post() -> Test {
    for pause in [1, 2, 3, 4] {
        let server = Server::new(pause, StatusCode::OK).await?;
        let error = server.expire_during(Box::pin(server.connect())).await?;
        let diagnostics = format!("{error} {error:?}");
        assert!(!diagnostics.contains("bootstrap-marker"));
        assert!(!diagnostics.contains("issued-marker"));
    }
    Ok(())
}

#[tokio::test]
async fn expiry_in_flight_does_not_authorize_the_next_operation() -> Test {
    let server = Server::new(5, StatusCode::OK).await?;
    server.expire_during(Box::pin(server.connect())).await?;
    let server = Server::new(8, StatusCode::OK).await?;
    let issued = server.connect().await?;
    let error = server.expire_during(inspect_then_write(&issued)).await?;
    assert!(error.to_string().contains("no longer authorized"));
    Ok(())
}

#[tokio::test]
async fn denied_first_guard_redirect_and_retry_status_cannot_trigger_another_request() -> Test {
    let server = Server::new(0, StatusCode::OK).await?;
    server.wire.clock.store(10, Ordering::SeqCst);
    assert!(server.connect().await.is_err());
    server.check(0, 1)?;
    for code in [
        StatusCode::TEMPORARY_REDIRECT,
        StatusCode::TOO_MANY_REQUESTS,
    ] {
        let server = Server::new(0, code).await?;
        assert!(server.connect().await.is_err());
        server.check(1, 1)?;
    }
    Ok(())
}

#[tokio::test]
async fn wrong_server_identity_and_expired_issued_token_cannot_dispatch() -> Test {
    let mut server = Server::new(0, StatusCode::OK).await?;
    let expired = super::guarded_client(
        server.config.clone(),
        || std::future::ready(true),
        Some(expiration(-1)?),
    )?;
    let api = Api::<ConfigMap>::namespaced(expired, "workload");
    let denied = api
        .replace("settings", &PostParams::default(), &ConfigMap::default())
        .await
        .err()
        .ok_or("expired credential accepted")?;
    assert!(denied.to_string().contains("no longer authorized"));
    server.check(0, 0)?;
    server.config.tls_server_name = Some("wrong.example.invalid".into());
    assert!(server.connect().await.is_err());
    server.check(0, 1)
}
