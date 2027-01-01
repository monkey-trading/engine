//! Serves the watcher's routes over HTTPS. The listener always serves the signed status on `GET /v1/status`. When the
//! config also sets `[prove.client]`, it serves the evidence route on `POST /v1/evidence` too. The TLS key and
//! certificate come from the files that `[listen]` names, and the listener speaks HTTP/1.1. The watcher is outside any
//! enclave, so there is no attested key to pin. The certificate is an ordinary one that a browser trusts, and an
//! operator renews it by replacing the files and restarting the watcher.
//!
//! A client that offers the X25519MLKEM768 key exchange gets it, as it does from the trading server.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Context;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_MAX_AGE,
    CONTENT_LENGTH, CONTENT_TYPE, ORIGIN, RETRY_AFTER, TRANSFER_ENCODING, VARY,
};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::Acceptor;
use rustls::{NamedGroup, ServerConfig};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::OwnedSemaphorePermit;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_rustls::LazyConfigAcceptor;
use tracing::{Instrument as _, debug, info};

use crate::config::ProxyProtocolSection;
use crate::limits::{ConnectionCaps, ConnectionSlot, ThrottledAlert};
use crate::watch::config::ListenSection;
use crate::watch::status::Board;
use crate::watch::submit::{Answer, Intake};

/// The number of the next request, which names its span.
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(0);
/// The evidence route's path.
const PATH: &str = "/v1/evidence";
/// How many connections are open at once, and how many one client address may hold.
const CONNECTIONS: usize = 256;
const PER_ADDRESS: usize = 8;
/// How long a client has to finish the TLS handshake, send its headers and send its body.
const READ_TIMEOUT: Duration = if cfg!(test) { Duration::from_secs(2) } else { Duration::from_secs(10) };
/// How long a connection lasts at most, which bounds a client that stops reading the answer. A connection takes one
/// request.
const LIFETIME: Duration = Duration::from_secs(60);

/// The bound listener and the task that serves it, which ends when this is dropped.
pub(in crate::watch) struct Listener {
    #[cfg(test)]
    pub(in crate::watch) address: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

/// The TLS configs that a ClientHello picks between: the default one, and one that takes X25519MLKEM768 alone for a
/// client that offers it.
type Configs = (Arc<ServerConfig>, Arc<ServerConfig>);

/// What the connections share.
struct Shared {
    /// The evidence route's intake, with `[prove.client]`; none answers the route 404.
    intake: Option<Intake>,
    /// The newest status, which `GET /v1/status` serves.
    board: Board,
    tls: Configs,
    origins: Vec<String>,
    proxy: Option<ProxyProtocolSection>,
    caps: Arc<ConnectionCaps>,
    /// The connections that each client address has opened in the last minute. The listener limits them before the
    /// TLS handshake, whether or not it serves the evidence route.
    connections: std::sync::Mutex<super::limits::Limits>,
    refused: ThrottledAlert,
    accept_failed: ThrottledAlert,
}

/// A connection's place under the caps: complete for a direct client, total only for a trusted proxy's connection
/// until its header names the client.
enum Place {
    Client(ConnectionSlot),
    Proxy(OwnedSemaphorePermit),
}

impl Listener {
    /// Binds `listen`'s address and serves the status from `board`, and the evidence route over `intake` when there is
    /// one.
    /// Error cases:
    /// - the certificate or key cannot be read or do not form a server config, or the address cannot be bound
    pub(in crate::watch) async fn bind(
        listen: &ListenSection,
        intake: Option<Intake>,
        board: Board,
    ) -> anyhow::Result<Self> {
        let tls = server_configs(&listen.certificate, &listen.key)?;
        let tcp = TcpListener::bind(listen.address)
            .await
            .with_context(|| format!("binding the watcher's listener on {}", listen.address))?;
        let address = tcp.local_addr().context("the watcher's listener's address")?;
        let evidence = intake.is_some();
        info!(%address, evidence, proxied = listen.proxy_protocol.is_some(), "the watcher serves its status over HTTPS");
        let shared = Arc::new(Shared {
            intake,
            board,
            tls,
            origins: listen.allowed_origins.clone(),
            proxy: listen.proxy_protocol.clone(),
            connections: std::sync::Mutex::new(super::limits::Limits::new(
                listen.requests_per_minute,
                listen.bytes_per_minute,
                listen.connections_per_minute,
                listen.total_bytes_per_minute,
                std::time::Instant::now(),
            )),
            caps: ConnectionCaps::raising(
                "watch_submit_connections_full",
                "the watcher's HTTPS connections are all open; clients are being refused",
                (CONNECTIONS, PER_ADDRESS),
            ),
            accept_failed: ThrottledAlert::new(
                "watch_submit_accept_failed",
                "the watcher's HTTPS listener cannot accept connections, as when the host is out of file descriptors",
            ),
            refused: ThrottledAlert::new(
                "watch_submit_proxy_refused",
                "a connection to the watcher's HTTPS listener has no valid PROXY protocol header; connections are being refused",
            ),
        });
        Ok(Self {
            #[cfg(test)]
            address,
            task: tokio::spawn(serve(tcp, shared)),
        })
    }

    /// Reports whether the task that accepts connections has ended, which only a panic does.
    pub(in crate::watch) fn ended(&self) -> bool {
        self.task.is_finished()
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Builds the TLS configs for `certificate`'s chain and `key`.
/// Error cases:
/// - a file cannot be read or holds no certificate or key, or the key does not match the certificate
fn server_configs(certificate: &Path, key: &Path) -> anyhow::Result<Configs> {
    let chain = CertificateDer::pem_file_iter(certificate)
        .with_context(|| format!("reading {}", certificate.display()))?
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("parsing {}", certificate.display()))?;
    anyhow::ensure!(!chain.is_empty(), "{} holds no certificate", certificate.display());
    let key = PrivateKeyDer::from_pem_file(key).with_context(|| format!("reading the key {}", key.display()))?;
    let config = |provider| -> anyhow::Result<Arc<ServerConfig>> {
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("TLS protocol versions")?
            .with_no_client_auth()
            .with_single_cert(chain.clone(), key.clone_key())
            .context("the certificate and key")?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    };
    Ok((config(crate::tls::provider())?, config(crate::tls::hybrid_only())?))
}

/// Accepts connections until the task is dropped. A connection over the caps is closed unread.
async fn serve(tcp: TcpListener, shared: Arc<Shared>) {
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new()).header_read_timeout(READ_TIMEOUT).keep_alive(false);
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let (stream, peer) = match tcp.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                // A client that reset its own connection is no fault of the route's.
                let own = matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::ConnectionReset
                );
                if !own {
                    shared.accept_failed.raise(&e);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                continue;
            }
        };
        let proxied = shared.proxy.as_ref().is_some_and(|proxy| proxy.trusts(peer.ip()));
        let place = if proxied {
            shared.caps.admit_total().map(Place::Proxy)
        } else {
            shared.caps.admit(peer.ip()).map(Place::Client)
        };
        let Some(place) = place else { continue };
        let (shared, http) = (shared.clone(), http.clone());
        connections.spawn(async move {
            let served = async {
                let opened = timeout(READ_TIMEOUT, handshake(stream, (peer, place), &shared)).await;
                let Ok(Some((client, slot, stream))) = opened else { return };
                let service = service_fn(move |req| {
                    let shared = shared.clone();
                    async move { Ok::<_, io::Error>(handle(&shared, client.ip(), req).await) }
                });
                let _slot = slot;
                if let Err(e) = http.serve_connection(TokioIo::new(stream), service).await {
                    debug!("connection closed: {e}");
                }
            };
            if timeout(LIFETIME, served).await.is_err() {
                debug!("a connection to the watcher's HTTPS listener was closed at its lifetime");
            }
        });
    }
}

/// Completes the connection's setup, with the PROXY protocol header first when the peer is a trusted proxy. It gives the
/// client's address, its place under the caps and the TLS stream.
async fn handshake(
    mut tcp: TcpStream,
    (peer, place): (SocketAddr, Place),
    shared: &Shared,
) -> Option<(SocketAddr, ConnectionSlot, tokio_rustls::server::TlsStream<TcpStream>)> {
    let (client, slot) = match place {
        Place::Client(slot) => (peer, slot),
        Place::Proxy(total) => {
            let client = crate::tls::proxy::client_behind(&mut tcp, peer, &shared.refused).await?;
            (client, shared.caps.claim(total, client.ip())?)
        }
    };
    // An address that opens connections faster than its share is closed before the handshake, which costs the route most.
    let admitted = shared
        .connections
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .charge_connection(client.ip(), std::time::Instant::now())
        .is_ok();
    if !admitted {
        debug!("a client address opened more connections than its share");
        return None;
    }
    match accept(tcp, &shared.tls).await {
        Ok(stream) => Some((client, slot, stream)),
        Err(e) => {
            debug!("TLS handshake failed: {e}");
            None
        }
    }
}

/// Completes the TLS handshake under the config the ClientHello asks for: the one that takes X25519MLKEM768 alone for a
/// client that offers it, and the default one for any other.
/// Error cases:
/// - the client sends no ClientHello, or the handshake fails
async fn accept(tcp: TcpStream, (default, hybrid): &Configs) -> io::Result<tokio_rustls::server::TlsStream<TcpStream>> {
    let start = LazyConfigAcceptor::new(Acceptor::default(), tcp).await?;
    let offers = start.client_hello().named_groups().is_some_and(|groups| groups.contains(&NamedGroup::X25519MLKEM768));
    start.into_stream(if offers { hybrid.clone() } else { default.clone() }).await
}

/// Answers one request.
async fn handle(shared: &Shared, client: IpAddr, req: Request<Incoming>) -> Response<Full<Bytes>> {
    let listed = listed_origin(shared, req.headers()).then(|| req.headers().get(ORIGIN).cloned()).flatten();
    let status = req.uri().path() == engine_wire::watcher::STATUS_PATH;
    // One span for the request, which the check and the append log under. It names no address.
    let span = tracing::info_span!("evidence", request = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed));
    let mut response = route(shared, client, req).instrument(span).await;
    // A listed origin may read the evidence route's answer, refusals included. The status route answers any origin.
    if let Some(origin) = listed.filter(|_| !status) {
        let headers = response.headers_mut();
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        headers.insert(VARY, "Origin".parse().expect("a header value"));
        headers.insert("access-control-expose-headers", "Retry-After".parse().expect("a header value"));
    }
    response
}

/// Returns whether the request names an origin that `allowed_origins` lists.
fn listed_origin(shared: &Shared, headers: &hyper::HeaderMap) -> bool {
    headers
        .get(ORIGIN)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|origin| shared.origins.iter().any(|listed| listed == origin))
}

/// Decides what the listener does with `req`.
async fn route(shared: &Shared, client: IpAddr, req: Request<Incoming>) -> Response<Full<Bytes>> {
    if req.uri().path() == engine_wire::watcher::STATUS_PATH {
        return status(shared, req.method());
    }
    let Some(intake) = shared.intake.as_ref().filter(|_| req.uri().path() == PATH) else {
        return reply(&Answer::refused(404, "no such route"));
    };
    if req.method() == Method::OPTIONS {
        let mut response = reply(&Answer::done());
        let headers = response.headers_mut();
        headers.insert(ACCESS_CONTROL_ALLOW_METHODS, "POST, OPTIONS".parse().expect("a header value"));
        headers.insert(ACCESS_CONTROL_ALLOW_HEADERS, "Content-Type".parse().expect("a header value"));
        headers.insert(ACCESS_CONTROL_MAX_AGE, "600".parse().expect("a header value"));
        return response;
    }
    if req.method() != Method::POST {
        return reply(&Answer::refused(405, "POST an answer or frame here"));
    }
    // A page on another site may not send an answer through a visitor's browser.
    if req.headers().get(ORIGIN).is_some() && !listed_origin(shared, req.headers()) {
        return reply(&Answer::refused(403, "this origin may not submit"));
    }
    // Only a JSON body, which a browser sends after a preflight.
    let kind = req.headers().get(CONTENT_TYPE).and_then(|value| value.to_str().ok()).and_then(|v| v.split(';').next());
    if !kind.is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json")) {
        return reply(&Answer::refused(415, "send the answer as application/json"));
    }
    if req.headers().contains_key(TRANSFER_ENCODING) {
        return reply(&Answer::refused(411, "send the body's Content-Length, not a chunked body"));
    }
    let length = req.headers().get(CONTENT_LENGTH).and_then(|value| value.to_str().ok()).and_then(|v| v.parse().ok());
    let Some(length) = length else { return reply(&Answer::refused(411, "send the body's Content-Length")) };
    if let Err(answer) = intake.admit(client, length) {
        return reply(&answer);
    }
    // The unit that `admit` took goes back when the request ends before its record is found not to verify, as when its
    // body does not arrive or the connection ends.
    let mut reservation = Reservation { intake, client, refunds: true };
    let limit = intake.max_body;
    let body = match timeout(READ_TIMEOUT, Limited::new(req.into_body(), limit).collect()).await {
        Ok(Ok(body)) => body.to_bytes(),
        Ok(Err(_)) => return reply(&Answer::refused(413, format!("a body is at most {limit} bytes"))),
        Err(_) => return reply(&Answer::refused(408, "the body was not sent in time")),
    };
    let (answer, invalid) = intake.judge(&body).await;
    reservation.refunds = !invalid;
    reply(&answer)
}

/// Answers `GET /v1/status` with the newest status and its two signatures, which any page may read, since the status is
/// public and signed. It answers 503 before the watcher has signed one.
fn status(shared: &Shared, method: &Method) -> Response<Full<Bytes>> {
    use engine_wire::watcher::{STATUS_SIGNATURE_HEADER, STATUS_SIGNATURE_PQ_HEADER};
    let any_origin = |mut response: Response<Full<Bytes>>| {
        let headers = response.headers_mut();
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().expect("a header value"));
        let exposed = format!("{STATUS_SIGNATURE_HEADER}, {STATUS_SIGNATURE_PQ_HEADER}, Retry-After");
        headers.insert("access-control-expose-headers", exposed.parse().expect("a header value"));
        response
    };
    if method == Method::OPTIONS {
        let mut response = reply(&Answer::done());
        response.headers_mut().insert(ACCESS_CONTROL_ALLOW_METHODS, "GET, OPTIONS".parse().expect("a header value"));
        return any_origin(response);
    }
    if method != Method::GET {
        return any_origin(reply(&Answer::refused(405, "GET the status here")));
    }
    let Some(published) = shared.board.latest() else {
        let wait = engine_wire::watcher::STATUS_INTERVAL_MS / 1000;
        return any_origin(reply(&Answer::refused(503, "the watcher has signed no status yet").after(wait)));
    };
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/json")
        .header("cache-control", "no-store")
        .header(STATUS_SIGNATURE_HEADER, published.ecdsa)
        .header(STATUS_SIGNATURE_PQ_HEADER, published.pq)
        .body(Full::new(Bytes::copy_from_slice(&published.body)))
        .expect("a response");
    any_origin(response)
}

/// Holds the unit that `admit` took from a client address's allowance of records that do not verify. The unit goes
/// back when this is dropped, unless `refunds` is false because the record failed to verify.
struct Reservation<'a> {
    intake: &'a Intake,
    client: IpAddr,
    refunds: bool,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if self.refunds {
            self.intake.refund(self.client);
        }
    }
}

/// Builds the HTTP response for `answer`: its status, and a JSON body that names the reason of a refusal.
fn reply(answer: &Answer) -> Response<Full<Bytes>> {
    let status = StatusCode::from_u16(answer.status).expect("a status code");
    let body = answer
        .reason
        .as_ref()
        .map_or_else(Bytes::new, |reason| Bytes::from(serde_json::json!({ "error": reason }).to_string()));
    let mut response = Response::builder().status(status);
    if answer.reason.is_some() {
        response = response.header(CONTENT_TYPE, "application/json");
    }
    if let Some(seconds) = answer.retry_after {
        response = response.header(RETRY_AFTER, seconds.to_string());
    }
    response.body(Full::new(body)).expect("a response")
}
