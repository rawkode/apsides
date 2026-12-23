//! A local, in-process HTTPS test server for `op_apsides_fetch`'s
//! "allowed" tests.
//!
//! Generates a throwaway self-signed leaf certificate with `rcgen` (its
//! default `ring`/`pem` features, matching the `ring` crypto backend
//! already chosen for `rustls`/`tokio-rustls` elsewhere in this crate),
//! accepts exactly one TLS connection on an ephemeral `127.0.0.1` port, and
//! serves one fixed, caller-supplied raw HTTP response. `test-util`-gated
//! (see `Cargo.toml`) so other crates' own tests can depend on `engine`
//! with that feature enabled and reuse this instead of re-implementing
//! their own self-signed-cert fixture.
//!
//! This is a *fixture-mode-only* construct: the certificate it generates
//! is never trusted by anything other than a test that explicitly passes
//! its `ca_der` as an `engine::FixtureEgressOverride::trust_anchor_der`
//! with `acknowledgement == engine::FIXTURE_ACKNOWLEDGEMENT` -- see that
//! constant's doc comment for why the two are gated together. To check
//! rejection of an untrusted issuer on loopback, use a different anchor.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use hickory_resolver::config::{ConnectionConfig, NameServerConfig};
use hickory_resolver::proto::op::{Message, Metadata};
use hickory_resolver::proto::rr::{Name, RData, Record, RecordType, rdata::A};
use hickory_resolver::proto::serialize::binary::BinEncodable;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls;
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

/// The DNS name every fixture certificate/server uses. Tests declare this
/// exact name in their `EgressPolicy::allowed`/`resolver_override`.
///
/// Deliberately under the `.invalid` special-use TLD (RFC 6761): every
/// fixture test that uses this name resolves it through
/// `EgressPolicy::resolver_override`, never a real DNS lookup, so a real
/// resolver never sees it.
pub const FIXTURE_HOST: &str = "apsides-fixture.invalid";

/// A second name every fixture certificate also covers (as an additional
/// SAN).
///
/// For a test that needs a hostname a *real* DNS resolver will actually
/// try to resolve rather than reject outright -- `.invalid` is hardcoded,
/// unconditionally NXDOMAIN in `hickory-resolver`'s own RFC-6761
/// special-use handling (`hickory_proto::rr::domain::usage::INVALID`),
/// which would make [`FIXTURE_HOST`] itself useless for such a test. Under
/// `.example` (also RFC 6761 reserved, but *not* one of the names
/// `hickory-resolver` special-cases), so it is safe to route to a real
/// (test-local) resolver instead of a well-known public one.
pub const RESOLVABLE_FIXTURE_HOST: &str = "apsides-fixture.example";

/// Start a single-use loopback nameserver.
///
/// Only the expected name can resolve, including when the resolver must
/// append a cluster search suffix.
/// The socket closes after the matching response or an idle timeout.
///
/// # Errors
///
/// Returns an error if the name is invalid or the UDP socket cannot be set up.
pub fn fixture_nameserver(host: &str) -> Result<NameServerConfig, String> {
    let mut expected = Name::from_ascii(host).map_err(|err| err.to_string())?;
    expected.set_fqdn(true);
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|err| err.to_string())?;
    socket
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|err| err.to_string())?;
    let addr = socket.local_addr().map_err(|err| err.to_string())?;
    let mut connection = ConnectionConfig::udp();
    connection.port = addr.port();
    let mut config = NameServerConfig::udp(addr.ip());
    config.connections = vec![connection];
    std::thread::spawn(move || {
        let mut buf = [0_u8; 512];
        while let Ok((len, from)) = socket.recv_from(&mut buf) {
            let Ok(request) = Message::from_vec(&buf[..len]) else {
                continue;
            };
            let mut response = Message::response(request.metadata.id, request.metadata.op_code);
            response.metadata = Metadata::response_from_request(&request.metadata);
            response.metadata.recursion_available = true;
            response.add_queries(request.queries.iter().cloned());
            let matched = request.queries.first().is_some_and(|query| {
                query.query_type() == RecordType::A && query.name() == &expected
            });
            if matched {
                response.add_answer(Record::from_rdata(
                    expected.clone(),
                    60,
                    RData::A(A(Ipv4Addr::LOCALHOST)),
                ));
            }
            let Ok(bytes) = response.to_bytes() else {
                continue;
            };
            if socket.send_to(&bytes, from).is_err() || matched {
                break;
            }
        }
    });
    Ok(config)
}

pub struct HttpsFixtureServer {
    pub addr: SocketAddr,
    pub ca_der: Vec<u8>,
    handle: std::thread::JoinHandle<Result<(), String>>,
}

impl HttpsFixtureServer {
    /// Starts the server on a dedicated background thread (with its own
    /// single-threaded tokio runtime -- this crate's own
    /// `invoke_handler_blocking`/`invoke_handler_with_watchdog` each build
    /// and own their own runtime too, so the fixture server cannot share
    /// one with the code under test). Accepts exactly one connection,
    /// reads and discards the request up through its header terminator,
    /// writes `response` verbatim, and exits -- enough for every
    /// `apsides.fetch` call in this crate's own tests, each of which
    /// issues exactly one request per server instance.
    ///
    /// # Errors
    ///
    /// Returns `Err` if certificate generation or the listening socket
    /// bind fails.
    pub fn start(response: &'static [u8]) -> Result<Self, String> {
        Self::start_internal(response, true)
    }

    /// Like [`Self::start`], but ends the connection by simply dropping it
    /// (no TLS `close_notify`) after writing `response`, rather than a
    /// clean `tls.shutdown()`. Used by the tests confirming `hyper` still
    /// completes a `Content-Length`-delimited response correctly without
    /// one (review round 5, B2) -- the crate's old hand-rolled client,
    /// which always read to EOF, could not have passed that case.
    ///
    /// # Errors
    ///
    /// See [`Self::start`].
    pub fn start_without_close_notify(response: &'static [u8]) -> Result<Self, String> {
        Self::start_internal(response, false)
    }

    fn start_internal(response: &'static [u8], send_close_notify: bool) -> Result<Self, String> {
        let CertifiedKey { cert, signing_key } = generate_simple_self_signed(vec![
            FIXTURE_HOST.to_owned(),
            RESOLVABLE_FIXTURE_HOST.to_owned(),
        ])
        .map_err(|err| format!("failed to generate the fixture certificate: {err}"))?;
        let cert_der = cert.der().clone();
        let ca_der = cert_der.to_vec();
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(signing_key.serialize_der()));

        let listener_std = std::net::TcpListener::bind("127.0.0.1:0")
            .map_err(|err| format!("failed to bind the fixture listener: {err}"))?;
        listener_std
            .set_nonblocking(true)
            .map_err(|err| format!("failed to set the fixture listener non-blocking: {err}"))?;
        let addr = listener_std
            .local_addr()
            .map_err(|err| format!("failed to read the fixture listener's local address: {err}"))?;

        let handle = std::thread::spawn(move || -> Result<(), String> {
            // Discarded deliberately: only fails if a provider was already
            // installed (by another test in this binary), which is fine.
            let _ignored = rustls::crypto::ring::default_provider().install_default();

            let server_config = rustls::ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(vec![cert_der], key_der)
                .map_err(|err| format!("failed to build the fixture TLS server config: {err}"))?;
            let acceptor = TlsAcceptor::from(Arc::new(server_config));

            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|err| {
                    format!("failed to build the fixture server's tokio runtime: {err}")
                })?;

            rt.block_on(async move {
                let listener = TcpListener::from_std(listener_std)
                    .map_err(|err| format!("failed to adopt the fixture listener: {err}"))?;
                let (tcp, _peer) = listener
                    .accept()
                    .await
                    .map_err(|err| format!("fixture accept failed: {err}"))?;
                let mut tls = acceptor
                    .accept(tcp)
                    .await
                    .map_err(|err| format!("fixture TLS handshake failed: {err}"))?;

                let mut buf = [0_u8; 4096];
                loop {
                    let read = tls
                        .read(&mut buf)
                        .await
                        .map_err(|err| format!("fixture request read failed: {err}"))?;
                    if read == 0 || buf[..read].windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }

                tls.write_all(response)
                    .await
                    .map_err(|err| format!("fixture response write failed: {err}"))?;
                if send_close_notify {
                    tls.shutdown()
                        .await
                        .map_err(|err| format!("fixture TLS shutdown failed: {err}"))?;
                }
                // Without `send_close_notify`, `tls` (and the underlying
                // `TcpStream`) is simply dropped here at the end of this
                // async block, closing the connection without a TLS
                // `close_notify`.
                Ok(())
            })
        });

        Ok(Self {
            addr,
            ca_der,
            handle,
        })
    }

    /// Joins the server thread, surfacing any server-side failure (bind,
    /// handshake, read/write) as a real test failure instead of silently
    /// dropping it.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the server thread panicked or reported its own
    /// error.
    pub fn join(self) -> Result<(), String> {
        match self.handle.join() {
            Ok(result) => result,
            Err(_panic) => Err("fixture server thread panicked".to_owned()),
        }
    }

    /// Like [`Self::start`], but accepts up to `connections` connections
    /// (each handled concurrently, after a small artificial delay before
    /// responding, so several concurrent `apsides.fetch` calls all stay in
    /// flight together rather than finishing one at a time), all serving
    /// the same `response`. `connections: 0` starts a server that accepts
    /// nothing at all and returns immediately -- used to confirm a request
    /// this crate rejects before dialing never opens a connection.
    ///
    /// Returns the server plus a shared counter of TCP connections
    /// actually accepted (incremented at `TcpListener::accept()`, before
    /// any TLS handshake), so a test can assert exactly how many
    /// connections were opened, independent of how many `apsides.fetch`
    /// calls were attempted.
    ///
    /// # Errors
    ///
    /// See [`Self::start`].
    pub fn start_multi(
        response: &'static [u8],
        connections: usize,
    ) -> Result<(Self, Arc<AtomicUsize>), String> {
        let CertifiedKey { cert, signing_key } = generate_simple_self_signed(vec![
            FIXTURE_HOST.to_owned(),
            RESOLVABLE_FIXTURE_HOST.to_owned(),
        ])
        .map_err(|err| format!("failed to generate the fixture certificate: {err}"))?;
        let cert_der = cert.der().clone();
        let ca_der = cert_der.to_vec();
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(signing_key.serialize_der()));

        let listener_std = std::net::TcpListener::bind("127.0.0.1:0")
            .map_err(|err| format!("failed to bind the fixture listener: {err}"))?;
        listener_std
            .set_nonblocking(true)
            .map_err(|err| format!("failed to set the fixture listener non-blocking: {err}"))?;
        let addr = listener_std
            .local_addr()
            .map_err(|err| format!("failed to read the fixture listener's local address: {err}"))?;

        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_for_thread = Arc::clone(&accepted);

        let handle = std::thread::spawn(move || -> Result<(), String> {
            let _ignored = rustls::crypto::ring::default_provider().install_default();

            let server_config = rustls::ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(vec![cert_der], key_der)
                .map_err(|err| format!("failed to build the fixture TLS server config: {err}"))?;
            let acceptor = TlsAcceptor::from(Arc::new(server_config));

            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|err| {
                    format!("failed to build the fixture server's tokio runtime: {err}")
                })?;

            rt.block_on(async move {
                let listener = TcpListener::from_std(listener_std)
                    .map_err(|err| format!("failed to adopt the fixture listener: {err}"))?;

                // A caller does not always know in advance exactly how
                // many of its concurrent client-side attempts will
                // actually reach the network (some tests exist precisely
                // to confirm several of them are rejected before ever
                // dialing) -- `connections` is an upper bound, accepted
                // within one overall deadline, not a count this loop
                // blocks forever waiting to reach exactly.
                let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                let mut tasks = Vec::new();
                for _ in 0..connections {
                    let (tcp, _peer) = match tokio::time::timeout_at(deadline, listener.accept()).await {
                        Ok(Ok(pair)) => pair,
                        Ok(Err(err)) => return Err(format!("fixture accept failed: {err}")),
                        Err(_elapsed) => break,
                    };
                    accepted_for_thread.fetch_add(1, Ordering::SeqCst);
                    let acceptor = acceptor.clone();
                    tasks.push(tokio::spawn(async move {
                        // Keeps every concurrent connection open long
                        // enough that several concurrent apsides.fetch
                        // calls are all still in flight together when
                        // this test inspects them, rather than finishing
                        // one at a time as each connection is accepted.
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        let mut tls = acceptor
                            .accept(tcp)
                            .await
                            .map_err(|err| format!("fixture TLS handshake failed: {err}"))?;
                        let mut buf = [0_u8; 4096];
                        loop {
                            let read = tls
                                .read(&mut buf)
                                .await
                                .map_err(|err| format!("fixture request read failed: {err}"))?;
                            if read == 0 || buf[..read].windows(4).any(|window| window == b"\r\n\r\n") {
                                break;
                            }
                        }
                        // A concurrency/budget test may cause the client
                        // to legitimately close its side early (e.g. once
                        // *it* decides a response has gone over its own
                        // cap) -- unlike `start`/`start_without_close_notify`
                        // (a single exact-behavior connection, where a
                        // write/shutdown failure is a real test-fixture
                        // problem), a write/shutdown failure here is not
                        // treated as this task's own failure, only logged.
                        if let Err(err) = tls.write_all(response).await {
                            eprintln!("[https_fixture] response write on a start_multi connection ended early (expected if the client closed early): {err}");
                        } else if let Err(err) = tls.shutdown().await {
                            eprintln!("[https_fixture] TLS shutdown on a start_multi connection failed (expected if the client already closed): {err}");
                        }
                        Ok::<(), String>(())
                    }));
                }

                for task in tasks {
                    task.await
                        .map_err(|err| format!("fixture connection task panicked: {err}"))??;
                }
                Ok(())
            })
        });

        Ok((
            Self {
                addr,
                ca_der,
                handle,
            },
            accepted,
        ))
    }
}
