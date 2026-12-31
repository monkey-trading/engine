//! Tests the evidence route. The tests cover how each request is answered, that a refusal stores nothing, and that
//! every line the route appends is whole. They also cover the route over TLS as a client meets it, with and without a
//! PROXY protocol header.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use alloy::primitives::B256;
use tokio::sync::mpsc;

use super::server::Listener;
use super::{Check, Intake, Verdict};
use crate::config::ProxyProtocolSection;
use crate::test_support::{capture_alerts_and_logs, scratch_dir};
use crate::watch::ListenSection;
use crate::watch::client::{ClientFile, ClientKind, ClientRecord};

const CLIENT: &str = "203.0.113.9";

fn dir(name: &str) -> PathBuf {
    let dir = scratch_dir(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A record naming `prefix`, whose signatures have the lengths of real ones: the route checks the signatures' lengths
/// and leaves their verification to the watcher.
fn record(prefix: u8, seq: u64) -> ClientRecord {
    ClientRecord {
        kind: ClientKind::Answer,
        epoch: 1,
        turn: 7,
        position: 1,
        seq,
        prefix: B256::repeat_byte(prefix),
        inner: B256::repeat_byte(0x99),
        signature: vec![1; 65].into(),
        pq_signature: vec![2; engine_wire::PQ_SIGNATURE_BYTES].into(),
    }
}

fn listen(dir: &std::path::Path) -> ListenSection {
    ListenSection {
        address: "127.0.0.1:0".parse().unwrap(),
        certificate: dir.join("cert.pem"),
        key: dir.join("key.pem"),
        allowed_origins: vec!["https://console.example.com".into()],
        proxy_protocol: None,
        requests_per_minute: 10,
        bytes_per_minute: 256 * 1024,
        connections_per_minute: 30,
        total_bytes_per_minute: 4 * 1024 * 1024,
        max_file_bytes: 1 << 30,
        max_body_bytes: 64 * 1024,
        chain_reads_per_minute: 36,
        stored_per_minute: 120,
    }
}

/// The watcher's side, standing in: the prefix's first byte picks the verdict.
fn stand_in(mut received: mpsc::Receiver<Check>) {
    tokio::spawn(async move {
        while let Some(check) = received.recv().await {
            let verdict = match check.signed.prefix.map(|prefix| prefix[0]) {
                Some(0xaa) => Verdict::Verified,
                Some(0xbb) => Verdict::Invalid("the ECDSA half does not verify under the epoch's signer"),
                Some(0xcc) => Verdict::Known,
                _ => Verdict::Unavailable("the chain cannot be read"),
            };
            check.reply.send(verdict).ok();
        }
    });
}

fn intake(dir: &std::path::Path, listen: &ListenSection) -> (Intake, PathBuf) {
    let (sender, received) = super::service::queue(64);
    stand_in(received);
    let answers = dir.join("client.jsonl");
    (Intake::new(listen, answers.clone(), sender), answers)
}

fn body(record: &ClientRecord) -> Vec<u8> {
    serde_json::to_vec(record).unwrap()
}

#[tokio::test]
async fn a_submission_that_verifies_is_appended_and_every_other_stores_nothing() {
    let dir = dir("watch-submit-answers");
    let (intake, answers) = intake(&dir, &listen(&dir));
    let client: IpAddr = CLIENT.parse().unwrap();

    assert_eq!(intake.submit(client, &body(&record(0xaa, 5))).await.status, 204);
    assert_eq!(intake.submit(client, &body(&record(0xaa, 5))).await.status, 204, "a record sent again is not appended");
    assert_eq!(intake.submit(client, &body(&record(0xcc, 5))).await.status, 204, "one held already is not appended");
    let refused = intake.submit(client, &body(&record(0xbb, 5))).await;
    assert_eq!((refused.status, refused.retry_after), (422, None));
    let busy = intake.submit(client, &body(&record(0xdd, 5))).await;
    assert_eq!((busy.status, busy.retry_after), (503, Some(30)));
    assert_eq!(intake.submit(client, b"not json").await.status, 400);
    let mut unknown = serde_json::to_value(record(0xaa, 6)).unwrap();
    unknown["extra"] = serde_json::json!(true);
    let unknown = intake.submit(client, unknown.to_string().as_bytes()).await;
    assert_eq!(unknown.status, 400, "a field it does not know is rejected");
    assert!(unknown.reason.unwrap().contains("extra"), "and named");
    let mut short = record(0xaa, 6);
    short.signature = vec![1; 64].into();
    assert_eq!(intake.submit(client, &body(&short)).await.status, 422);
    let mut odd = record(0xaa, 7);
    odd.pq_signature = vec![2; 100].into();
    assert_eq!(intake.submit(client, &body(&odd)).await.status, 422);
    let mut frame = record(0xaa, 8);
    (frame.kind, frame.pq_signature) = (ClientKind::Frame, Vec::new().into());
    assert_eq!(
        intake.submit(client, &body(&frame)).await.status,
        204,
        "a frame no chain point signs has no ML-DSA half"
    );

    let kept = std::fs::read_to_string(&answers).unwrap();
    let kept: Vec<ClientRecord> = kept.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let seqs: Vec<(u64, u8)> = kept.iter().map(|record| (record.seq, record.prefix[0])).collect();
    assert_eq!(seqs, [(5, 0xaa), (8, 0xaa)], "only what verified, once: {seqs:?}");
}

#[tokio::test]
async fn a_route_with_no_watcher_behind_it_or_a_full_queue_answers_503_at_once() {
    let dir = dir("watch-submit-gone");
    let client: IpAddr = CLIENT.parse().unwrap();
    let (sender, received) = super::service::queue(64);
    drop(received);
    let intake = Intake::new(&listen(&dir), dir.join("client.jsonl"), sender);
    assert_eq!(intake.submit(client, &body(&record(0xaa, 5))).await.status, 503);
    assert!(!dir.join("client.jsonl").exists(), "nothing is stored");

    // A queue that nothing drains: the first submission fills it, and the next is told to wait without waiting.
    let (sender, _held) = mpsc::channel(1);
    let intake = Arc::new(Intake::new(&listen(&dir), dir.join("client.jsonl"), sender));
    let waiting = tokio::spawn({
        let intake = intake.clone();
        async move { intake.submit(client, &body(&record(0xaa, 5))).await }
    });
    tokio::task::yield_now().await;
    let answer =
        tokio::time::timeout(std::time::Duration::from_secs(1), intake.submit(client, &body(&record(0xaa, 6))))
            .await
            .expect("a full queue answers at once");
    assert_eq!((answer.status, answer.retry_after), (503, Some(30)));
    waiting.abort();
}

#[tokio::test]
async fn the_route_stores_no_more_records_a_minute_than_it_may() {
    let dir = dir("watch-submit-stored");
    let client: IpAddr = CLIENT.parse().unwrap();
    let listen = ListenSection { stored_per_minute: 2, ..listen(&dir) };
    let (intake, answers) = intake(&dir, &listen);
    assert_eq!(intake.submit(client, &body(&record(0xaa, 1))).await.status, 204);
    assert_eq!(intake.submit(client, &body(&record(0xaa, 2))).await.status, 204);
    assert_eq!(intake.submit(client, &body(&record(0xaa, 3))).await.status, 503, "the poll cannot read more");
    assert_eq!(std::fs::read_to_string(&answers).unwrap().lines().count(), 2);
}

#[tokio::test]
async fn bodies_that_are_not_records_use_none_of_the_bytes_all_clients_share() {
    let dir = dir("watch-submit-total");
    let listen = ListenSection { total_bytes_per_minute: 20_000, ..listen(&dir) };
    let (intake, _) = intake(&dir, &listen);
    let client: IpAddr = CLIENT.parse().unwrap();
    for _ in 0..5 {
        assert_eq!(intake.submit(client, &[b'x'; 10_000]).await.status, 400);
    }
    assert_eq!(intake.submit(client, &body(&record(0xaa, 1))).await.status, 204, "a record still fits");
    assert_eq!(intake.submit(client, &body(&record(0xaa, 2))).await.status, 204);
    let over = intake.submit(client, &body(&record(0xaa, 3))).await;
    assert_eq!(over.status, 429, "the records have used the bytes");
    assert!(over.retry_after.is_some());
}

#[tokio::test]
async fn a_body_past_its_bound_or_a_client_past_its_share_is_refused_before_it_is_read() {
    let dir = dir("watch-submit-limits");
    let (intake, _) = intake(&dir, &listen(&dir));
    let client: IpAddr = CLIENT.parse().unwrap();
    assert_eq!(intake.admit(client, 64 * 1024 + 1).unwrap_err().status, 413);
    for _ in 0..10 {
        intake.admit(client, 9_000).expect("ten requests a minute");
        intake.refund(client);
    }
    let over = intake.admit(client, 9_000).unwrap_err();
    assert_eq!(over.status, 429);
    assert!(over.retry_after.is_some_and(|wait| wait >= 1), "it says when to come back");

    // An address that sends records that do not verify is refused after three, whatever its other share.
    let forger: IpAddr = "198.51.100.77".parse().unwrap();
    for seq in 0..3 {
        intake.admit(forger, 100).expect("within its share");
        assert_eq!(intake.submit(forger, &body(&record(0xbb, seq))).await.status, 422);
    }
    assert_eq!(intake.admit(forger, 100).unwrap_err().status, 429);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_submissions_append_whole_lines_a_poll_never_reads_in_halves() {
    let dir = dir("watch-submit-whole");
    let listen = ListenSection { stored_per_minute: 1_000, ..listen(&dir) };
    let (intake, answers) = intake(&dir, &listen);
    let intake = Arc::new(intake);
    let client: IpAddr = CLIENT.parse().unwrap();
    let tasks: Vec<_> = (0..64u64)
        .map(|seq| {
            let intake = intake.clone();
            tokio::spawn(async move { intake.submit(client, &body(&record(0xaa, seq))).await.status })
        })
        .collect();
    for task in tasks {
        assert_eq!(task.await.unwrap(), 204);
    }
    let text = std::fs::read_to_string(&answers).unwrap();
    assert!(text.ends_with('\n'));
    assert_eq!(text.lines().count(), 64);
    assert!(text.lines().all(|line| serde_json::from_str::<ClientRecord>(line).is_ok()), "every line is whole");

    // A line the poll finds before its newline is waited for, not read in part, and is read once it is whole.
    let path = dir.join("half.jsonl");
    let line = serde_json::to_string(&record(0xaa, 1)).unwrap();
    let (first, rest) = line.split_at(line.len() / 2);
    std::fs::write(&path, first).unwrap();
    let mut file = ClientFile::open(path.clone(), &dir);
    assert!(file.read_new().lines.is_empty(), "half a line is not a line");
    std::fs::write(&path, format!("{first}{rest}\n")).unwrap();
    assert_eq!(file.read_new().lines.len(), 1, "the whole line is read");
}

/// A self-signed certificate for localhost, written as the PEM files the route reads.
fn certificate(dir: &std::path::Path) {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap().self_signed(&key).unwrap();
    std::fs::write(dir.join("cert.pem"), cert.pem()).unwrap();
    std::fs::write(dir.join("key.pem"), key.serialize_pem()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_route_over_tls_answers_a_client_as_it_answers_the_intake() {
    let dir = dir("watch-submit-tls");
    certificate(&dir);
    let listen = listen(&dir);
    let (intake, answers) = intake(&dir, &listen);
    let listener = Listener::bind(&listen, intake).await.expect("the route binds");
    let url = format!("https://localhost:{}/v1/evidence", listener.address.port());
    let client = reqwest::Client::builder().danger_accept_invalid_certs(true).build().unwrap();
    let console = "https://console.example.com";
    let post = |record: ClientRecord, origin: Option<&str>| {
        let mut request = client.post(&url).json(&record);
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        async move { request.send().await.expect("an answer") }
    };

    let accepted = post(record(0xaa, 9), Some(console)).await;
    assert_eq!(accepted.status(), 204);
    assert_eq!(accepted.headers()["access-control-allow-origin"], console, "a listed origin may read the answer");
    let refused = post(record(0xbb, 9), Some(console)).await;
    assert_eq!(refused.status(), 422);
    let reason: serde_json::Value = refused.json().await.unwrap();
    assert!(reason["error"].as_str().unwrap().contains("ECDSA"), "{reason}");
    let elsewhere = post(record(0xaa, 10), Some("https://elsewhere.example")).await;
    assert_eq!(elsewhere.status(), 403, "a page on another site may not submit");
    assert!(elsewhere.headers().get("access-control-allow-origin").is_none());
    assert_eq!(post(record(0xaa, 11), None).await.status(), 204, "a client that is no page sends no origin");
    let text = client.post(&url).body(body(&record(0xaa, 12))).send().await.unwrap();
    assert_eq!(text.status(), 415, "a body that is not JSON would not need a preflight");
    let preflight = client.request(reqwest::Method::OPTIONS, &url).header("origin", console).send().await.unwrap();
    assert_eq!(preflight.status(), 204);
    assert_eq!(preflight.headers()["access-control-allow-headers"], "Content-Type");
    assert_eq!(client.get(&url).send().await.unwrap().status(), 405);
    let wrong = client.post(url.replace("evidence", "elsewhere")).send().await.unwrap();
    assert_eq!(wrong.status(), 404);
    let json = |bytes: Vec<u8>| client.post(&url).header("content-type", "application/json").body(bytes);
    assert_eq!(json(vec![b'x'; 64 * 1024 + 1]).send().await.unwrap().status(), 413);
    let lines = std::fs::read_to_string(&answers).unwrap().lines().count();
    assert_eq!(lines, 2, "the two that verified and were allowed");
    drop(listener);
}

/// A TLS client config that trusts any certificate, for a test route's own.
fn trusting() -> Arc<rustls::ClientConfig> {
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, Error, SignatureScheme};

    #[derive(Debug)]
    struct Anything;
    impl ServerCertVerifier for Anything {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, Error> {
            Ok(ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            crate::tls::provider().signature_verification_algorithms.supported_schemes()
        }
    }
    let config = rustls::ClientConfig::builder_with_provider(crate::tls::provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Anything))
        .with_no_client_auth();
    Arc::new(config)
}

/// Sends `request`, bytes of HTTP, to the route at `route` over TLS after a PROXY protocol header that names `client`, or
/// with no header, and returns the status code of the answer. It returns none when the route closes the connection
/// without one.
async fn raw_request(route: SocketAddr, client: Option<&str>, request: &[u8]) -> Option<u16> {
    use ppp::v2::{Builder, Command, Protocol, Version};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let mut tcp = tokio::net::TcpStream::connect(route).await.ok()?;
    if let Some(client) = client {
        let client: SocketAddr = client.parse().unwrap();
        let proxy_side: SocketAddr = "192.0.2.1:443".parse().unwrap();
        let header =
            Builder::with_addresses(Version::Two | Command::Proxy, Protocol::Stream, (client, proxy_side)).build();
        tcp.write_all(&header.unwrap()).await.ok()?;
    }
    let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(trusting()).connect(name, tcp).await.ok()?;
    tls.write_all(request).await.ok()?;
    let mut answer = Vec::new();
    // The route closes after one request, and a close without a TLS close notice is an error after the answer.
    tls.read_to_end(&mut answer).await.ok();
    String::from_utf8_lossy(&answer).split(' ').nth(1)?.parse().ok()
}

/// Returns a request that posts `record` as JSON.
fn post_request(record: &ClientRecord) -> Vec<u8> {
    let body = body(record);
    let head = format!(
        "POST /v1/evidence HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    [head.as_bytes(), &body].concat()
}

/// Posts `record` to the route at `route` as the client a PROXY protocol header names, or with no header, and gives
/// the status line's code.
async fn post_behind_proxy(route: SocketAddr, client: Option<&str>, record: &ClientRecord) -> Option<u16> {
    raw_request(route, client, &post_request(record)).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn behind_a_trusted_proxy_the_header_names_the_client_the_limits_count() {
    let dir = dir("watch-submit-proxy");
    certificate(&dir);
    let proxy = ProxyProtocolSection { trusted: vec!["127.0.0.0/8".parse().unwrap()] };
    let listen = ListenSection { proxy_protocol: Some(proxy), requests_per_minute: 3, ..listen(&dir) };
    let (intake, answers) = intake(&dir, &listen);
    let listener = Listener::bind(&listen, intake).await.expect("the route binds");
    let route = listener.address;

    // Every connection comes from the loopback, the proxy, yet three requests of a client are all it may send.
    for seq in 0..3 {
        let status = post_behind_proxy(route, Some("198.51.100.1:4000"), &record(0xaa, seq)).await;
        assert_eq!(status, Some(204), "request {seq}");
    }
    let fourth = post_behind_proxy(route, Some("198.51.100.1:4001"), &record(0xaa, 3)).await;
    assert_eq!(fourth, Some(429), "the header's client has used its share");
    let other = post_behind_proxy(route, Some("198.51.100.2:4000"), &record(0xaa, 4)).await;
    assert_eq!(other, Some(204), "another client behind the same proxy has its own");
    // The proxy's own connection sends a header; one without a header is no connection to this route.
    assert_eq!(post_behind_proxy(route, None, &record(0xaa, 5)).await, None, "a trusted peer with no header is closed");
    assert_eq!(std::fs::read_to_string(&answers).unwrap().lines().count(), 4);
    drop(listener);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_address_holds_a_few_connections_and_gives_them_back() {
    let dir = dir("watch-submit-caps");
    certificate(&dir);
    let listen = listen(&dir);
    let (intake, _) = intake(&dir, &listen);
    let listener = Listener::bind(&listen, intake).await.expect("the route binds");
    let mut held = Vec::new();
    for _ in 0..8 {
        held.push(tokio::net::TcpStream::connect(listener.address).await.unwrap());
    }
    // The ninth connection from the same address is closed unread: a read ends at once.
    let mut ninth = tokio::net::TcpStream::connect(listener.address).await.unwrap();
    let mut byte = [0u8; 1];
    let closed =
        tokio::time::timeout(std::time::Duration::from_secs(2), tokio::io::AsyncReadExt::read(&mut ninth, &mut byte));
    assert!(matches!(closed.await, Ok(Ok(0) | Err(_))), "the ninth connection is closed");
    // A place given back is taken again, which is seen as a connection that the route holds open.
    held.pop();
    let mut taken = false;
    for _ in 0..50 {
        let mut again = tokio::net::TcpStream::connect(listener.address).await.unwrap();
        let wait = std::time::Duration::from_millis(200);
        if tokio::time::timeout(wait, tokio::io::AsyncReadExt::read(&mut again, &mut byte)).await.is_err() {
            taken = true;
            break;
        }
    }
    assert!(taken, "a connection is held open again once one is given back");
    drop(listener);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_copies_of_one_record_are_appended_once_and_use_one_stored_record() {
    let dir = dir("watch-submit-copies");
    let listen = ListenSection { stored_per_minute: 2, ..listen(&dir) };
    let (intake, answers) = intake(&dir, &listen);
    let intake = Arc::new(intake);
    let client: IpAddr = CLIENT.parse().unwrap();
    let copies: Vec<_> = (0..10)
        .map(|_| {
            let intake = intake.clone();
            tokio::spawn(async move { intake.submit(client, &body(&record(0xaa, 5))).await.status })
        })
        .collect();
    for copy in copies {
        assert_eq!(copy.await.unwrap(), 204);
    }
    assert_eq!(std::fs::read_to_string(&answers).unwrap().lines().count(), 1, "one line for ten copies");
    assert_eq!(
        intake.submit(client, &body(&record(0xaa, 6))).await.status,
        204,
        "one of the two stored records is left"
    );
    assert_eq!(std::fs::read_to_string(&answers).unwrap().lines().count(), 2);
}

#[tokio::test]
async fn records_in_flight_count_against_an_addresss_few_records_that_do_not_verify() {
    let dir = dir("watch-submit-inflight");
    let (intake, _) = intake(&dir, &listen(&dir));
    let client: IpAddr = "198.51.100.88".parse().unwrap();
    for _ in 0..3 {
        intake.admit(client, 100).expect("within its share");
    }
    assert_eq!(intake.admit(client, 100).unwrap_err().status, 429, "three are in flight, and a fourth waits");
    // A record that verifies gives its place back.
    assert_eq!(intake.submit(client, &body(&record(0xaa, 1))).await.status, 204);
    intake.admit(client, 100).expect("a place is free again");
}

#[tokio::test]
async fn a_full_file_is_answered_503_and_left_as_it_was() {
    let dir = dir("watch-submit-fullfile");
    let listen = ListenSection { max_file_bytes: 100, ..listen(&dir) };
    let (intake, answers) = intake(&dir, &listen);
    let client: IpAddr = CLIENT.parse().unwrap();
    assert_eq!(
        intake.submit(client, &body(&record(0xaa, 1))).await.status,
        204,
        "the first record fits the empty file"
    );
    let kept = std::fs::read(&answers).unwrap();
    let full = intake.submit(client, &body(&record(0xaa, 2))).await;
    assert_eq!((full.status, full.retry_after), (503, Some(30)));
    assert_eq!(std::fs::read(&answers).unwrap(), kept, "nothing is appended");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_outside_the_trusted_ranges_counts_as_itself_and_cannot_name_a_client() {
    let dir = dir("watch-submit-untrusted");
    certificate(&dir);
    let proxy = ProxyProtocolSection { trusted: vec!["198.51.100.0/24".parse().unwrap()] };
    let listen = ListenSection { proxy_protocol: Some(proxy), requests_per_minute: 2, ..listen(&dir) };
    let (intake, _) = intake(&dir, &listen);
    let listener = Listener::bind(&listen, intake).await.expect("the route binds");
    let route = listener.address;
    // A header from a peer that is no proxy is no header: the bytes fail the TLS handshake.
    assert_eq!(post_behind_proxy(route, Some("203.0.113.5:4000"), &record(0xaa, 1)).await, None);
    // A plain connection counts under the peer's own address, whatever a header would have said.
    assert_eq!(post_behind_proxy(route, None, &record(0xaa, 2)).await, Some(204));
    assert_eq!(post_behind_proxy(route, None, &record(0xaa, 3)).await, Some(204));
    assert_eq!(
        post_behind_proxy(route, None, &record(0xaa, 4)).await,
        Some(429),
        "two requests are this address's share"
    );
    drop(listener);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chunked_body_is_answered_411_and_a_body_that_stalls_408() {
    let dir = dir("watch-submit-bodies");
    certificate(&dir);
    let listen = listen(&dir);
    let (intake, _) = intake(&dir, &listen);
    let listener = Listener::bind(&listen, intake).await.expect("the route binds");
    let route = listener.address;
    let chunked = b"POST /v1/evidence HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
                    Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
    assert_eq!(raw_request(route, None, chunked).await, Some(411));
    let no_length = b"POST /v1/evidence HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\r\n";
    assert_eq!(raw_request(route, None, no_length).await, Some(411));
    // The head names a body of 100 bytes that never comes.
    let stalled = b"POST /v1/evidence HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
                    Content-Length: 100\r\n\r\n";
    assert_eq!(raw_request(route, None, stalled).await, Some(408));
    drop(listener);
}

/// Returns the names of the alerts raised so far.
fn raised(alerts: &mut mpsc::UnboundedReceiver<crate::test_support::Alert>) -> Vec<String> {
    let mut names = Vec::new();
    while let Ok(alert) = alerts.try_recv() {
        names.push(alert.get("alert").cloned().unwrap_or_default());
    }
    names
}

#[tokio::test]
async fn each_limit_that_rejects_clients_raises_its_warning() {
    let (_guard, mut alerts, _logs) = capture_alerts_and_logs();
    let client: IpAddr = CLIENT.parse().unwrap();

    // The stored records for the minute.
    let dir_stored = dir("watch-submit-alert-stored");
    let listen_stored = ListenSection { stored_per_minute: 1, ..listen(&dir_stored) };
    let (intake_stored, _) = intake(&dir_stored, &listen_stored);
    assert_eq!(intake_stored.submit(client, &body(&record(0xaa, 1))).await.status, 204);
    assert_eq!(intake_stored.submit(client, &body(&record(0xaa, 2))).await.status, 503);
    assert_eq!(raised(&mut alerts), ["watch_submit_saturated"]);

    // The queue of checks.
    let dir_queue = dir("watch-submit-alert-queue");
    let (sender, _held) = mpsc::channel(1);
    let queue = Arc::new(Intake::new(&listen(&dir_queue), dir_queue.join("client.jsonl"), sender));
    let waiting = tokio::spawn({
        let queue = queue.clone();
        async move { queue.submit(client, &body(&record(0xaa, 1))).await }
    });
    tokio::task::yield_now().await;
    assert_eq!(queue.submit(client, &body(&record(0xaa, 2))).await.status, 503);
    assert_eq!(raised(&mut alerts), ["watch_submit_saturated"]);
    waiting.abort();

    // The bytes that all clients share.
    let dir_bytes = dir("watch-submit-alert-bytes");
    let listen_bytes = ListenSection { total_bytes_per_minute: 100, ..listen(&dir_bytes) };
    let (intake_bytes, _) = intake(&dir_bytes, &listen_bytes);
    assert_eq!(intake_bytes.submit(client, &body(&record(0xaa, 1))).await.status, 429);
    assert_eq!(raised(&mut alerts), ["watch_submit_saturated"]);

    // A file that is full.
    let dir_full = dir("watch-submit-alert-full");
    let listen_full = ListenSection { max_file_bytes: 100, ..listen(&dir_full) };
    let (intake_full, _) = intake(&dir_full, &listen_full);
    assert_eq!(intake_full.submit(client, &body(&record(0xaa, 1))).await.status, 204);
    assert_eq!(intake_full.submit(client, &body(&record(0xaa, 2))).await.status, 503);
    assert_eq!(raised(&mut alerts), ["watch_submit_unwritable"]);
}

#[tokio::test]
async fn an_address_that_opens_more_connections_than_its_share_is_closed_before_the_handshake() {
    let dir = dir("watch-submit-connection-rate");
    certificate(&dir);
    let listen = ListenSection { connections_per_minute: 2, ..listen(&dir) };
    let (intake, _) = intake(&dir, &listen);
    let listener = Listener::bind(&listen, intake).await.expect("the route binds");
    let route = listener.address;
    assert_eq!(post_behind_proxy(route, None, &record(0xaa, 1)).await, Some(204));
    assert_eq!(post_behind_proxy(route, None, &record(0xaa, 2)).await, Some(204));
    assert_eq!(post_behind_proxy(route, None, &record(0xaa, 3)).await, None, "the third connection is closed");
    drop(listener);
}

#[tokio::test]
async fn a_trusted_proxys_connection_with_no_header_raises_its_warning() {
    let (_guard, mut alerts, _logs) = capture_alerts_and_logs();
    let dir = dir("watch-submit-proxy-alert");
    certificate(&dir);
    let proxy = ProxyProtocolSection { trusted: vec!["127.0.0.0/8".parse().unwrap()] };
    let listen = ListenSection { proxy_protocol: Some(proxy), ..listen(&dir) };
    let (intake, _) = intake(&dir, &listen);
    let listener = Listener::bind(&listen, intake).await.expect("the route binds");
    assert_eq!(post_behind_proxy(listener.address, None, &record(0xaa, 1)).await, None);
    assert_eq!(raised(&mut alerts), ["watch_submit_proxy_refused"]);
    drop(listener);
}
