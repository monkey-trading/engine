//! The wrapped-requests dev scenario: a TLS-inspecting proxy whose root the client trusts sits in front of the
//! trading server, and reads every byte of the TLS traffic. The client reads the encryption key from the verified
//! attestation and wraps every request to it; its order fills, its account read and its stream's quotes arrive, and
//! every answer and frame verifies under the attested identity. The proxy sees only wrapped bodies: no route, account,
//! order, signature or quote in either direction. When the proxy swaps the encryption key in the attestation it relays
//! for its own, the client's check of the attestation fails, and the request it was about to send is never sent.

mod proxy;

use engine_verify::{Attestation, verify_mock_attestation};
use engine_wire::wrap::{EncryptionKey, Exchange, InnerAnswer, InnerRequest, WRAPPED_PATH, seeded_rng, wrap};
use engine_wire::{
    CHALLENGE_HEADER, Connection, Deployment, FrameVerifier, MAX_HEARTBEAT_INTERVAL_MS, PQ_SIGNATURE_HEADER, Received,
    SEQ_HEADER, SIGNATURE_HEADER, SentRequest, SignedFrame, Signer, TIME_HEADER, verify_received,
};
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use super::*;
use crate::tls::{TlsIdentity, serve};
use proxy::Inspecting;

/// The challenge of each wrapped request, which travels inside the wrap.
const CHALLENGE: &str = "3b9c2e718f0e5c2a9b7d41e6a3c0f19d2e84b7c65a1d0e3f9b2c7a48e6d1f05a";
/// The stream connection's challenge, which its opening request carries in the clear.
const STREAM_CHALLENGE: &str = "c65a1d0e3f9b2c7a48e6d1f05a3b9c2e718f0e5c2a9b7d41e6a3c0f19d2e84b7";

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_a_tls_inspecting_proxy_sees_only_wrapped_requests() {
    let node = Node::start("wrapped-proxy", true).await;
    let tls = TlsIdentity::generate().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node_addr = listener.local_addr().unwrap();
    let (acceptors, app, limits) = (tls.acceptors.clone(), router(node.state.clone()), node.state.limits.clone());
    tokio::spawn(serve(listener, acceptors, app, limits, dev_config().api));
    let proxy = Inspecting::start(node_addr, tls.public_key_sha256).await;
    let client = Client::through(&proxy);

    // The client verifies the attestation the proxy relays, and reads the identity and the encryption key from it.
    let (signer, encryption) = client.attested().await.expect("the relayed attestation verifies");
    let trader = key(1);
    let account = eip712::address(trader.verifying_key());
    node.onboard(&trader).await;

    // A signed order, wrapped to the key of the attestation the client verifies first, fills. Its answer opens and
    // verifies on the plaintext.
    let order = serde_json::to_vec(&order(&trader, 1)).unwrap();
    let filled = client.send_attested("POST", "/v1/orders", &order, 1).await.expect("the order is sent");
    assert_eq!(filled.status, 200, "{}", String::from_utf8_lossy(&filled.body));
    let events: Value = serde_json::from_slice(&filled.body).unwrap();
    assert!(events.as_array().unwrap().iter().any(|event| event["type"] == "fill"), "{events}");
    // A read of the account, wrapped, shows the position.
    let read = client.call(&encryption, &signer, "GET", &format!("/v1/accounts/{account}"), b"", 2).await;
    let read: Value = serde_json::from_slice(&read.body).unwrap();
    assert_eq!(read["positions"]["1"]["qty"], "0.01", "{read}");
    // The account's quotes arrive wrapped on the signed stream, each frame verifying under the identity.
    let quote = client.quote(&encryption, &signer, account).await;
    assert_eq!(quote["type"], "quote");

    let (to_node, to_client) = (proxy.to_node(), proxy.to_client());
    assert!(contains(&to_node, format!("POST {WRAPPED_PATH}").as_bytes()), "no wrapped request passed the proxy");
    let account_hex = hex::encode(account.0);
    for (what, clear) in [
        ("the order route", &b"/v1/orders"[..]),
        ("the account route", b"/v1/accounts/"),
        ("the account", account_hex.as_bytes()),
        ("the challenge", CHALLENGE.as_bytes()),
    ] {
        assert!(!contains(&to_node, clear), "the proxy read {what} in a request: {}", around(&to_node, clear));
    }
    for (what, clear) in [
        ("the order's signature", filled.signature.as_bytes()),
        ("the fill", b"\"fill\""),
        ("the account", account_hex.as_bytes()),
        // A quote's type, as a frame's message holds it escaped, and as it would appear bare.
        ("a quote", br#"\"type\":\"quote\""#),
        ("a quote", br#""type":"quote""#),
    ] {
        assert!(
            !contains(&to_client, clear),
            "the proxy read {what} in an answer or frame: {}",
            around(&to_client, clear)
        );
    }

    // The proxy swaps the encryption key it relays for its own. The client's check of the attestation fails, so the
    // request it was about to wrap is never sent.
    let forged = engine_wire::wrap::DecryptionKey::from_seed(&[0x66; 32]);
    proxy.swap(encryption.to_base64().as_bytes(), forged.encryption_key().to_base64().as_bytes());
    let sent = proxy.to_node().len();
    let path = format!("/v1/accounts/{account}");
    let refused = client.send_attested("GET", &path, b"", 3).await.err().expect("a request went to the swapped key");
    assert!(
        format!("{refused:#}").contains("the served encryption key is not the one the bundle binds"),
        "{refused:#}"
    );
    let after = proxy.to_node();
    assert!(!contains(&after[sent..], WRAPPED_PATH.as_bytes()), "the client sent a request after the key swap");
}

// ── Helpers ──

/// A client that trusts the proxy's root, such as a device that the proxy's operator manages.
struct Client {
    proxy: SocketAddr,
    tls: TlsConnector,
}

/// An answer the client opened and verified, and the value of its `X-Engine-Signature`.
struct Answer {
    status: u16,
    body: Vec<u8>,
    signature: String,
}

impl Client {
    /// Returns a client of `proxy`, whose root it alone trusts.
    fn through(proxy: &Inspecting) -> Self {
        let mut roots = RootCertStore::empty();
        roots.add(proxy.root.clone()).unwrap();
        let config = ClientConfig::builder_with_provider(crate::tls::provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        Self { proxy: proxy.addr, tls: TlsConnector::from(Arc::new(config)) }
    }

    /// Returns the identity and the encryption key from the attestation that the proxy relays, once it verifies as a
    /// mock attestation. A client never wraps to a key that no verified attestation identifies.
    /// Error cases:
    /// - the attestation does not verify, or identifies no encryption key
    async fn attested(&self) -> anyhow::Result<(Signer, EncryptionKey)> {
        let (status, body) = self.exchange("GET", "/v1/attestation", "application/json", Vec::new()).await;
        anyhow::ensure!(status == 200, "the attestation answered {status}");
        let attestation: Attestation = serde_json::from_slice(&body)?;
        let bundle = verify_mock_attestation(&attestation)?;
        let pq = bundle.pq_public_key.expect("a v3 bundle binds an ML-DSA key");
        let key = bundle.encryption_key.ok_or_else(|| anyhow::anyhow!("the attestation names no encryption key"))?;
        Ok((Signer::hybrid(bundle.enclave_address, pq), key))
    }

    /// Sends `method` of `path` with `body`, only once the attestation that the proxy relays verifies. The request is
    /// wrapped to the key that the attestation identifies.
    /// Error cases:
    /// - the attestation does not verify, or identifies no encryption key: nothing is sent
    async fn send_attested(&self, method: &str, path: &str, body: &[u8], seed: u8) -> anyhow::Result<Answer> {
        let (signer, key) = self.attested().await?;
        Ok(self.call(&key, &signer, method, path, body, seed).await)
    }

    /// Returns `method` of `path` with `body`, wrapped to `key` with a generator seeded from `seed` and posted through
    /// the proxy; the answer opened and verified under `signer`.
    async fn call(
        &self,
        key: &EncryptionKey,
        signer: &Signer,
        method: &str,
        path: &str,
        body: &[u8],
        seed: u8,
    ) -> Answer {
        let request = InnerRequest {
            method: method.into(),
            path: path.into(),
            challenge: Some(CHALLENGE.into()),
            version: None,
            body: body.to_vec(),
        };
        let (wrapped, mut end) = wrap(key, Exchange::Request, &request.encode(), &mut seeded_rng([seed; 32])).unwrap();
        let (status, sealed) = self.exchange("POST", WRAPPED_PATH, "application/octet-stream", wrapped).await;
        assert_eq!(status, 200, "the wrapped request was refused: {}", String::from_utf8_lossy(&sealed));
        let answer = InnerAnswer::decode(&end.unwrap(&sealed).unwrap()).unwrap();
        let header = |name: &str| answer.header(name);
        let received = Received {
            status: answer.status,
            signature: header(SIGNATURE_HEADER),
            pq_signature: header(PQ_SIGNATURE_HEADER),
            time: header(TIME_HEADER),
            seq: header(SEQ_HEADER),
            challenge: header(CHALLENGE_HEADER),
            body: &answer.body,
            ..Received::default()
        };
        let sent = SentRequest { method, path_and_query: path, body };
        verify_received(signer, &deployment(), &challenge(), &sent, &received).expect("the answer verifies");
        let signature = header(SIGNATURE_HEADER).expect("a verified answer is signed").to_owned();
        Answer { status: answer.status, body: answer.body.clone(), signature }
    }

    /// Returns the first quote for `account` in market 1 on a signed stream connection through the proxy, its op
    /// wrapped to `key`; every frame verified under `signer`, those after the op opened first.
    async fn quote(&self, key: &EncryptionKey, signer: &Signer, account: AccountId) -> Value {
        let query = format!("/v1/stream?signed=1&challenge={STREAM_CHALLENGE}");
        let url = format!("wss://localhost:{}{query}", self.proxy.port());
        let (mut ws, _) = tokio_tungstenite::client_async(url, self.connect().await).await.unwrap();
        let connection = Connection::new(engine_wire::parse_challenge(STREAM_CHALLENGE).unwrap(), &query);
        let mut verifier = FrameVerifier::new(signer.clone(), deployment(), connection, MAX_HEARTBEAT_INTERVAL_MS);
        let op = format!(r#"{{"op":"quotes","account":"{account}","markets":[1]}}"#);
        let (first, mut end) = wrap(key, Exchange::Stream, op.as_bytes(), &mut seeded_rng([9; 32])).unwrap();
        ws.send(WsMessage::binary(first)).await.unwrap();
        let mut wrapped = false;
        loop {
            let message = timeout(Duration::from_secs(10), ws.next()).await.expect("a frame").unwrap().unwrap();
            let text = match message {
                WsMessage::Text(text) if !wrapped => text.to_string(),
                WsMessage::Text(text) => panic!("a frame went out in the clear after a wrapped one: {text}"),
                WsMessage::Binary(bytes) => {
                    wrapped = true;
                    String::from_utf8(end.unwrap(&bytes).expect("the frame opens")).unwrap()
                }
                _ => continue,
            };
            let frame: SignedFrame = serde_json::from_str(&text).unwrap();
            assert_eq!(verifier.verify(&frame, 0), Ok(()), "frame {}", frame.n);
            let msg: Value = serde_json::from_str(&frame.msg).unwrap();
            if msg["type"] == "quote" {
                assert!(wrapped, "a quote went out in the clear");
                return msg;
            }
        }
    }

    /// Returns one HTTP/1.1 exchange through the proxy: the status and the body.
    async fn exchange(&self, method: &str, path: &str, content_type: &str, body: Vec<u8>) -> (u16, Vec<u8>) {
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(self.connect().await)).await.unwrap();
        let request = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost")
            .header("content-type", content_type)
            .body(Full::new(Bytes::from(body)))
            .unwrap();
        let response = async move {
            let response = sender.send_request(request).await.unwrap();
            let status = response.status().as_u16();
            (status, response.into_body().collect().await.unwrap().to_bytes().to_vec())
        };
        let (answer, _) = tokio::join!(response, connection);
        answer
    }

    /// Returns a TLS connection to the proxy, which presents a certificate for `localhost` its root issued.
    async fn connect(&self) -> TlsStream<tokio::net::TcpStream> {
        let tcp = tokio::net::TcpStream::connect(self.proxy).await.unwrap();
        self.tls.connect(ServerName::try_from("localhost").unwrap(), tcp).await.unwrap()
    }
}

/// Returns the deployment that the node's answers identify, which is the dev config's.
fn deployment() -> Deployment {
    let cfg = dev_config();
    Deployment { chain_id: cfg.custody.chain_id, vault: cfg.custody.vault.parse::<AccountId>().unwrap().0 }
}

/// Returns `CHALLENGE`'s bytes.
fn challenge() -> [u8; 32] {
    engine_wire::parse_challenge(CHALLENGE).unwrap()
}

/// Returns whether `haystack` holds `needle`, in any case, as an address may be written in its checksum's mixed case.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    position(haystack, needle).is_some()
}

/// Returns where `haystack` first holds `needle`, in any case.
fn position(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window.eq_ignore_ascii_case(needle))
}

/// Returns the text around the first place `haystack` holds `needle`, to name what a failed check found.
fn around(haystack: &[u8], needle: &[u8]) -> String {
    position(haystack, needle).map_or_else(String::new, |at| {
        String::from_utf8_lossy(&haystack[at.saturating_sub(300)..(at + needle.len() + 100).min(haystack.len())])
            .into_owned()
    })
}
