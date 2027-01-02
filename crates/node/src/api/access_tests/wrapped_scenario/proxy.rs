//! A TLS-inspecting proxy, as a corporate network or a compromised device runs one: it terminates the client's TLS
//! under a certificate that a root the client trusts issued, relays the plaintext to the node over TLS pinned to the
//! node's key, and keeps a copy of every byte it relays each way. Told to, it also swaps bytes in what it relays to
//! the client for bytes of its own length, as a proxy that wants a client to wrap to its key would.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

/// What the proxy saw and does: every byte it relayed each way, and the swap it applies toward the client.
#[derive(Default)]
struct Shared {
    to_node: Vec<u8>,
    to_client: Vec<u8>,
    swap: Option<(Vec<u8>, Vec<u8>)>,
}

/// A running proxy: where clients reach it, the root its certificate chains to, and what it saw.
pub(super) struct Inspecting {
    pub addr: SocketAddr,
    pub root: CertificateDer<'static>,
    shared: Arc<Mutex<Shared>>,
}

impl Inspecting {
    /// Returns a proxy on a free loopback port in front of the node at `node`, whose TLS key hashes to `pin`.
    pub(super) async fn start(node: SocketAddr, pin: [u8; 32]) -> Self {
        let ca_key = KeyPair::generate().unwrap();
        let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = CertifiedIssuer::self_signed(ca, ca_key).unwrap();
        let leaf_key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec!["localhost".to_owned()]).unwrap().signed_by(&leaf_key, &ca).unwrap();
        let config = ServerConfig::builder_with_provider(crate::tls::provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone(), ca.der().clone()],
                PrivatePkcs8KeyDer::from(leaf_key.serialize_der()).into(),
            )
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let relaying = shared.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let (acceptor, shared) = (acceptor.clone(), relaying.clone());
                tokio::spawn(async move {
                    let Ok(client) = acceptor.accept(tcp).await else { return };
                    let upstream = crate::admin::connect_pinned("127.0.0.1", node.port(), pin).await.unwrap();
                    let (client_read, client_write) = tokio::io::split(client);
                    let (node_read, node_write) = tokio::io::split(upstream);
                    tokio::join!(
                        relay(client_read, node_write, shared.clone(), false),
                        relay(node_read, client_write, shared, true)
                    );
                });
            }
        });
        Self { addr, root: ca.der().clone(), shared }
    }

    /// Returns every byte clients sent through the proxy.
    pub(super) fn to_node(&self) -> Vec<u8> {
        self.shared.lock().unwrap().to_node.clone()
    }

    /// Returns every byte the proxy passed on to clients.
    pub(super) fn to_client(&self) -> Vec<u8> {
        self.shared.lock().unwrap().to_client.clone()
    }

    /// Replaces `from` with `to`, of its length, in what the node sends clients from now on.
    pub(super) fn swap(&self, from: &[u8], to: &[u8]) {
        assert_eq!(from.len(), to.len(), "a swap keeps the length, so no header the proxy passes on goes wrong");
        self.shared.lock().unwrap().swap = Some((from.to_vec(), to.to_vec()));
    }
}

/// Copies `from` to `to` until either ends, recording each byte as `toward_client` says, and applying the swap
/// to what goes toward the client. The last bytes read are held back only while they are the start of the swapped
/// pattern, until the rest of it arrives.
async fn relay(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    shared: Arc<Mutex<Shared>>,
    toward_client: bool,
) {
    let mut held = Vec::new();
    let mut buffer = vec![0; 16 * 1024];
    loop {
        let read = from.read(&mut buffer).await.unwrap_or(0);
        held.extend_from_slice(&buffer[..read]);
        let ready = {
            let mut shared = shared.lock().unwrap();
            let keep = match (&shared.swap, toward_client) {
                (Some((pattern, replacement)), true) => {
                    replace(&mut held, pattern, replacement);
                    // At the end of the stream, nothing more can complete a pattern.
                    if read == 0 { 0 } else { partial_match(&held, pattern) }
                }
                _ => 0,
            };
            let ready: Vec<u8> = held.drain(..held.len().saturating_sub(keep)).collect();
            let seen = if toward_client { &mut shared.to_client } else { &mut shared.to_node };
            seen.extend_from_slice(&ready);
            ready
        };
        if to.write_all(&ready).await.is_err() || read == 0 {
            let _ = to.shutdown().await;
            return;
        }
    }
}

/// Returns the length of the longest end of `bytes` that is the start of `pattern` but not the whole of it.
fn partial_match(bytes: &[u8], pattern: &[u8]) -> usize {
    (1..pattern.len().min(bytes.len() + 1)).rev().find(|&length| bytes.ends_with(&pattern[..length])).unwrap_or(0)
}

/// Replaces every `pattern` in `bytes` with `replacement`, of its length.
fn replace(bytes: &mut [u8], pattern: &[u8], replacement: &[u8]) {
    let mut at = 0;
    while let Some(found) = bytes[at..].windows(pattern.len()).position(|window| window == pattern) {
        bytes[at + found..at + found + pattern.len()].copy_from_slice(replacement);
        at += found + pattern.len();
    }
}
