//! The key exchange each kind of client and server agrees on: X25519MLKEM768 whenever both offer it, a
//! classical group with a peer that lacks ML-KEM, and no connection between a hybrid-only side and a
//! peer that lacks it.

use std::io;

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName};
use rustls::server::Acceptor;
use rustls::{ClientConfig, NamedGroup, RootCertStore, ServerConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_rustls::{LazyConfigAcceptor, TlsConnector};

use super::*;

/// A provider offering X25519 alone, as a peer without ML-KEM does.
pub(crate) fn classical() -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider { kx_groups: vec![kx_group::X25519], ..default_provider() })
}

fn names(provider: &CryptoProvider) -> Vec<NamedGroup> {
    provider.kx_groups.iter().map(|group| group.name()).collect()
}

/// An empty 200 that closes the connection.
const EMPTY: &str = "HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";

/// A loopback HTTPS server on a provider, under a leaf for `127.0.0.1` that its own CA issued. It takes
/// one connection, sends the groups its client's hello offered, in the client's order, and the group its
/// handshake agreed on (`None` for a failed handshake), then answers one request: with an empty 200, a
/// response of the test's, or, if it stalls, headers promising a body it never sends.
pub(crate) struct Server {
    pub(crate) port: u16,
    root: CertificateDer<'static>,
    pub(crate) offered: oneshot::Receiver<Vec<NamedGroup>>,
    pub(crate) agreed: oneshot::Receiver<Option<NamedGroup>>,
}

impl Server {
    pub(crate) async fn start(provider: Arc<CryptoProvider>) -> Self {
        Self::serve(provider, Some(EMPTY.to_owned())).await
    }

    pub(crate) async fn stalling(provider: Arc<CryptoProvider>) -> Self {
        Self::serve(provider, None).await
    }

    /// A server that answers its request with `response`, a whole HTTP/1.1 response.
    pub(crate) async fn answering(provider: Arc<CryptoProvider>, response: String) -> Self {
        Self::serve(provider, Some(response)).await
    }

    /// Its origin, `https://127.0.0.1:<port>`.
    pub(crate) fn origin(&self) -> String {
        format!("https://127.0.0.1:{}", self.port)
    }

    async fn serve(provider: Arc<CryptoProvider>, response: Option<String>) -> Self {
        let ca_key = KeyPair::generate().expect("a CA key");
        let mut ca = CertificateParams::new(Vec::<String>::new()).expect("CA parameters");
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let root = ca.self_signed(&ca_key).expect("a CA certificate").der().clone();
        let key = KeyPair::generate().expect("a leaf key");
        let params = CertificateParams::new(vec!["127.0.0.1".to_owned()]).expect("leaf parameters");
        let leaf = params.signed_by(&key, &Issuer::new(ca, ca_key)).expect("a leaf certificate");
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("TLS protocol versions")
            .with_no_client_auth()
            .with_single_cert(vec![leaf.der().clone()], PrivatePkcs8KeyDer::from(key.serialize_der()).into())
            .expect("a server config");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        let ((offer, offered), (agree, agreed)) = (oneshot::channel(), oneshot::channel());
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.expect("a connection");
            let Ok(start) = LazyConfigAcceptor::new(Acceptor::default(), tcp).await else {
                let _ = (offer.send(Vec::new()), agree.send(None));
                return;
            };
            let _ = offer.send(start.client_hello().named_groups().map(<[NamedGroup]>::to_vec).unwrap_or_default());
            let Ok(mut tls) = start.into_stream(Arc::new(config)).await else {
                let _ = agree.send(None);
                return;
            };
            let _ = agree.send(tls.get_ref().1.negotiated_key_exchange_group().map(|group| group.name()));
            let (mut request, mut buf) = (Vec::new(), [0; 1024]);
            while !request.ends_with(b"\r\n\r\n") {
                match tls.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            let Some(response) = response else {
                let _ = tls.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\n").await;
                // Holds the connection open past any deadline a test sets, and sends nothing more.
                tokio::time::sleep(std::time::Duration::from_secs(300)).await;
                return;
            };
            let _ = tls.write_all(response.as_bytes()).await;
            let _ = tls.shutdown().await;
        });
        Server { port, root, offered, agreed }
    }

    /// A TLS handshake with this server from a client on `provider` that trusts its CA: the group the
    /// client agreed on.
    async fn handshake(&self, provider: Arc<CryptoProvider>) -> io::Result<Option<NamedGroup>> {
        let mut roots = RootCertStore::empty();
        roots.add(self.root.clone()).expect("the CA's root");
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("TLS protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        let tcp = TcpStream::connect(("127.0.0.1", self.port)).await?;
        let name = ServerName::try_from("127.0.0.1").expect("an IP address");
        let tls = TlsConnector::from(Arc::new(config)).connect(name, tcp).await?;
        Ok(tls.get_ref().1.negotiated_key_exchange_group().map(|group| group.name()))
    }
}

#[test]
fn the_provider_offers_the_hybrid_group_first_and_hybrid_only_offers_nothing_else() {
    use NamedGroup::{X25519, X25519MLKEM768, secp256r1, secp384r1};
    // aws-lc-rs's default order, which reqwest builds its own clients on too: `prefer-post-quantum` must stay on.
    assert_eq!(names(&provider()), [X25519MLKEM768, X25519, secp256r1, secp384r1]);
    assert_eq!(names(&hybrid_only()), [X25519MLKEM768]);
}

#[tokio::test]
async fn both_providers_agree_on_the_hybrid_group_with_the_node() {
    for client in [provider(), hybrid_only()] {
        let server = Server::start(provider()).await;
        assert_eq!(server.handshake(client).await.expect("a handshake"), Some(NamedGroup::X25519MLKEM768));
        assert_eq!(server.agreed.await.expect("the server's view"), Some(NamedGroup::X25519MLKEM768));
    }
}

#[tokio::test]
async fn a_peer_without_ml_kem_connects_to_the_provider_on_x25519() {
    // A browser or client reaching the API, and a venue or provider the node reaches.
    let server = Server::start(provider()).await;
    assert_eq!(server.handshake(classical()).await.expect("a handshake"), Some(NamedGroup::X25519));
    let server = Server::start(classical()).await;
    assert_eq!(server.handshake(provider()).await.expect("a handshake"), Some(NamedGroup::X25519));
}

#[tokio::test]
async fn a_hybrid_only_client_refuses_a_peer_without_ml_kem() {
    let server = Server::start(classical()).await;
    assert!(server.handshake(hybrid_only()).await.is_err(), "no common group, so no handshake");
    assert_eq!(server.offered.await.expect("the client's hello"), [NamedGroup::X25519MLKEM768]);
    assert_eq!(server.agreed.await.expect("the server's view"), None);
}

#[tokio::test]
async fn reqwests_own_clients_agree_on_the_hybrid_group() {
    // Built as alloy's RPC clients and the archive's are: roots only, no TLS config of ours.
    let server = Server::start(provider()).await;
    let root = reqwest::Certificate::from_der(&server.root).expect("the CA's root");
    let client = reqwest::Client::builder().tls_certs_only([root]).build().expect("a client");
    let response = client.get(format!("https://127.0.0.1:{}/", server.port)).send().await.expect("a response");
    assert_eq!(response.status(), 200);
    assert_eq!(server.agreed.await.expect("the server's view"), Some(NamedGroup::X25519MLKEM768));
}
