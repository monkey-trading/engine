//! The key exchange the API agrees on: X25519MLKEM768 with a client that offers it, and a classical group
//! with one that does not, as a browser without ML-KEM.

use rustls::NamedGroup;
use rustls::crypto::aws_lc_rs::{default_provider, kx_group};

use super::*;

/// A TLS 1.3 connection to `node` from 127.0.0.1 on `provider`, accepting the node's key unpinned.
async fn connect_on(node: &TestNode, provider: Arc<CryptoProvider>) -> io::Result<ClientTls<TcpStream>> {
    let verifier = Arc::new(PinnedKey { pin: None, seen: Arc::default(), provider: provider.clone() });
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    let tcp = TcpStream::connect((V4, node.port)).await?;
    TlsConnector::from(Arc::new(config)).connect(ServerName::try_from("engine").unwrap(), tcp).await
}

fn agreed(conn: &ClientTls<TcpStream>) -> Option<NamedGroup> {
    conn.get_ref().1.negotiated_key_exchange_group().map(|group| group.name())
}

#[tokio::test]
async fn the_api_agrees_on_the_hybrid_group_and_serves_a_client_without_it() {
    let node = TestNode::start(api(), V4).await;
    let mut hybrid = connect_on(&node, hybrid_only()).await.expect("a hybrid-only client");
    assert_eq!(agreed(&hybrid), Some(NamedGroup::X25519MLKEM768));
    assert_eq!(http(&mut hybrid, "GET", "/v1/health", "").await.0, 200);

    let classical = Arc::new(CryptoProvider { kx_groups: vec![kx_group::X25519], ..default_provider() });
    let mut conn = connect_on(&node, classical).await.expect("a client without ML-KEM");
    assert_eq!(agreed(&conn), Some(NamedGroup::X25519));
    assert_eq!(http(&mut conn, "GET", "/v1/health", "").await.0, 200);
}

#[tokio::test]
async fn the_api_takes_the_hybrid_group_from_a_client_that_lists_it_after_a_classical_one() {
    // rustls follows the client's order, so without the API's choice of config this client would get X25519.
    let node = TestNode::start(api(), V4).await;
    let groups = vec![kx_group::X25519, kx_group::X25519MLKEM768];
    let classical_first = Arc::new(CryptoProvider { kx_groups: groups, ..default_provider() });
    let mut conn = connect_on(&node, classical_first).await.expect("a client listing X25519 first");
    assert_eq!(agreed(&conn), Some(NamedGroup::X25519MLKEM768));
    assert_eq!(http(&mut conn, "GET", "/v1/health", "").await.0, 200);
}
