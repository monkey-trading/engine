//! The TLS a standby or member reaches another trading server over: the X25519MLKEM768 key exchange alone, since
//! every trading server offers it, so a peer without ML-KEM in its place is refused; and the public roots, or, in
//! development only, no certificate check, since the operator's enclave-keyed frame signatures authenticate what
//! it serves.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use tracing::warn;

/// The TLS config for another trading server: X25519MLKEM768 alone (`tls::hybrid_only`), with Mozilla's compiled-in
/// roots, or a verifier that accepts any certificate when the config says so.
pub(super) fn tls(danger_accept_invalid_certs: bool) -> anyhow::Result<Arc<rustls::ClientConfig>> {
    let config = rustls::ClientConfig::builder_with_provider(crate::tls::hybrid_only())
        .with_safe_default_protocol_versions()
        .context("TLS protocol versions")?;
    let config = if danger_accept_invalid_certs {
        warn!("standby.danger_accept_invalid_certs: the operator's TLS certificate is not verified");
        config.dangerous().with_custom_certificate_verifier(Arc::new(AcceptAnyCert)).with_no_client_auth()
    } else {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        config.with_root_certificates(roots).with_no_client_auth()
    };
    Ok(Arc::new(config))
}

/// An HTTP client for a call to the operator's own API, such as a standby key's vouch: the stream's TLS (`tls`),
/// so it takes X25519MLKEM768 alone, no redirect, and `deadline` for the whole call, the response's body included.
/// Error cases:
/// - the TLS config or the client cannot be built
pub(crate) fn node_client(danger_accept_invalid_certs: bool, deadline: Duration) -> anyhow::Result<reqwest::Client> {
    let config = Arc::unwrap_or_clone(tls(danger_accept_invalid_certs)?);
    reqwest::Client::builder()
        .timeout(deadline)
        .tls_backend_preconfigured(config)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .context("building the node client")
}

/// A certificate verifier that accepts anything: development only, behind
/// `standby.danger_accept_invalid_certs`, which a production build refuses. It authenticates
/// nothing; the operator's enclave-keyed frame signatures do.
#[derive(Debug)]
struct AcceptAnyCert;

impl rustls::client::danger::ServerCertVerifier for AcceptAnyCert {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![
            rustls::SignatureScheme::RSA_PKCS1_SHA256,
            rustls::SignatureScheme::RSA_PKCS1_SHA384,
            rustls::SignatureScheme::RSA_PKCS1_SHA512,
            rustls::SignatureScheme::ECDSA_NISTP256_SHA256,
            rustls::SignatureScheme::ECDSA_NISTP384_SHA384,
            rustls::SignatureScheme::ED25519,
            rustls::SignatureScheme::RSA_PSS_SHA256,
            rustls::SignatureScheme::RSA_PSS_SHA384,
            rustls::SignatureScheme::RSA_PSS_SHA512,
        ]
    }
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;
    use rustls::NamedGroup;
    use tokio::net::TcpListener;
    use tokio_tungstenite::{Connector, MaybeTlsStream, accept_async, connect_async_tls_with_config};

    use super::*;
    use crate::feeds::tests::rwa_support::TlsFront;
    use crate::tls::provider;
    use crate::tls::provider::tests::{Server, classical};

    const DEADLINE: Duration = Duration::from_millis(500);

    #[test]
    fn the_stream_takes_the_hybrid_group_alone_with_or_without_certificate_checks() {
        for danger_accept_invalid_certs in [false, true] {
            let config = tls(danger_accept_invalid_certs).expect("a config");
            let groups: Vec<_> = config.crypto_provider().kx_groups.iter().map(|group| group.name()).collect();
            assert_eq!(groups, [NamedGroup::X25519MLKEM768], "{danger_accept_invalid_certs}");
        }
    }

    /// The operator's stream over a TLS front on `provider`: the key exchange it agreed on, or the failure.
    async fn stream_through(
        front: &TlsFront,
        provider: Arc<rustls::crypto::CryptoProvider>,
    ) -> anyhow::Result<NamedGroup> {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let plain = format!("ws://{}", listener.local_addr().expect("an address"));
        let operator = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.expect("a connection");
            let mut ws = accept_async(tcp).await.expect("a handshake");
            let _ = ws.next().await;
        });
        let (url, relay) = front.relay_on(&plain, provider).await;
        let connector = Connector::Rustls(tls(true).expect("a config"));
        let connected = connect_async_tls_with_config(url.as_str(), None, false, Some(connector)).await;
        relay.abort();
        let (ws, _) = connected?;
        let MaybeTlsStream::Rustls(stream) = ws.get_ref() else { anyhow::bail!("not TLS") };
        let agreed = stream.get_ref().1.negotiated_key_exchange_group().map(|group| group.name());
        drop(ws);
        let _ = operator.await;
        agreed.context("no group")
    }

    #[tokio::test]
    async fn the_stream_agrees_on_the_hybrid_group_and_refuses_an_operator_without_it() {
        let front = TlsFront::new();
        assert_eq!(stream_through(&front, provider()).await.expect("a stream"), NamedGroup::X25519MLKEM768);
        assert!(stream_through(&front, classical()).await.is_err(), "no hybrid group, so no stream");
    }

    #[tokio::test]
    async fn the_node_client_agrees_on_the_hybrid_group_and_refuses_a_node_without_it() {
        let server = Server::start(provider()).await;
        let url = format!("https://127.0.0.1:{}/", server.port);
        let response = node_client(true, DEADLINE).unwrap().get(&url).send().await.expect("a response");
        assert_eq!(response.status(), 200);
        assert_eq!(server.agreed.await.expect("the server's view"), Some(NamedGroup::X25519MLKEM768));

        let server = Server::start(classical()).await;
        let url = format!("https://127.0.0.1:{}/", server.port);
        assert!(node_client(true, DEADLINE).unwrap().get(&url).send().await.is_err(), "no hybrid group");
        assert_eq!(server.agreed.await.expect("the server's view"), None);
    }

    #[tokio::test]
    async fn archive_reads_take_the_hybrid_group_alone_from_a_trading_server_and_first_from_a_mirror_or_bucket() {
        let get =
            |http: &reqwest::Client, server: &Server| http.get(format!("https://127.0.0.1:{}/", server.port)).send();
        let origin = |server: &Server| format!("https://127.0.0.1:{}", server.port);
        let archive = crate::standby::archive::archive_client(true).unwrap();

        let server = Server::start(classical()).await;
        assert!(get(archive.node(&origin(&server)), &server).await.is_err(), "a trading server without ML-KEM");
        let server = Server::start(provider()).await;
        assert_eq!(get(archive.node(&origin(&server)), &server).await.expect("a trading server").status(), 200);
        assert_eq!(server.agreed.await.expect("the server's view"), Some(NamedGroup::X25519MLKEM768));

        let server = Server::start(classical()).await;
        let mirrored = archive.clone().with_mirrors(&[format!("{}/", origin(&server))]);
        assert_eq!(get(mirrored.node(&origin(&server)), &server).await.expect("a mirror").status(), 200);
        assert_eq!(server.agreed.await.expect("the server's view"), Some(NamedGroup::X25519));
        let server = Server::start(classical()).await;
        assert_eq!(get(archive.public(), &server).await.expect("the bucket").status(), 200);
    }

    #[tokio::test]
    async fn the_node_clients_deadline_covers_a_body_that_never_comes() {
        let server = Server::stalling(provider()).await;
        let url = format!("https://127.0.0.1:{}/", server.port);
        let started = tokio::time::Instant::now();
        let read = async { node_client(true, DEADLINE).unwrap().get(&url).send().await?.bytes().await };
        let read = tokio::time::timeout(Duration::from_secs(30), read).await.expect("the client's own deadline");
        assert!(read.is_err(), "a body that never arrives is an error");
        assert!(started.elapsed() < Duration::from_secs(10), "within the deadline, not the test's bound");
    }
}
