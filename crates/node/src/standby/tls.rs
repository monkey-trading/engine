//! The TLS a standby or member follows the operator's stream over: the X25519MLKEM768 key exchange first, and a
//! classical one with an operator on a release from before it, so a rotation set can mix the two while it upgrades;
//! and the public roots, or, in development only, no certificate check, since the operator's enclave-keyed frame
//! signatures authenticate the stream's content. A stream that agrees on a classical exchange raises the Warning
//! `peer_tls_classical` naming the operator, until it agrees on X25519MLKEM768 again.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use rustls::NamedGroup;
use tokio::net::TcpStream;
use tokio_tungstenite::MaybeTlsStream;
use tracing::warn;

/// The TLS config for the stream: X25519MLKEM768 first (`tls::provider`), with Mozilla's compiled-in roots, or a
/// verifier that accepts any certificate when the config says so. Frame signatures authenticate the stream's
/// content.
pub(super) fn tls(danger_accept_invalid_certs: bool) -> anyhow::Result<Arc<rustls::ClientConfig>> {
    let config = rustls::ClientConfig::builder_with_provider(crate::tls::provider())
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
/// so it offers X25519MLKEM768 first, no redirect, and `deadline` for the whole call, the response's body
/// included. The stream to the same operator reports the key exchange (`agreed_key_exchange`).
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

/// The key exchange `stream` agreed on, `None` without TLS, which the copy records (`Chain::key_exchange`).
pub(super) fn agreed_key_exchange(stream: &MaybeTlsStream<TcpStream>) -> Option<NamedGroup> {
    let MaybeTlsStream::Rustls(tls) = stream else { return None };
    tls.get_ref().1.negotiated_key_exchange_group().map(|group| group.name())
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
    use tokio::net::TcpListener;
    use tokio_tungstenite::{Connector, accept_async, connect_async_tls_with_config};

    use super::*;
    use engine_core::types::AccountId;

    use crate::feeds::tests::rwa_support::TlsFront;
    use crate::log::CheckpointDomain;
    use crate::standby::chain::Chain;
    use crate::test_support::capture_alerts_and_resolutions;
    use crate::tls::provider;
    use crate::tls::provider::tests::{Server, classical};

    const DEADLINE: Duration = Duration::from_millis(500);

    #[tokio::test]
    async fn the_node_client_prefers_the_hybrid_group_and_reaches_an_earlier_release() {
        let server = Server::start(provider()).await;
        let url = format!("https://127.0.0.1:{}/", server.port);
        let response = node_client(true, DEADLINE).unwrap().get(&url).send().await.expect("a response");
        assert_eq!(response.status(), 200);
        assert_eq!(server.agreed.await.expect("the server's view"), Some(NamedGroup::X25519MLKEM768));

        let server = Server::start(classical()).await;
        let url = format!("https://127.0.0.1:{}/", server.port);
        let response = node_client(true, DEADLINE).unwrap().get(&url).send().await.expect("a classical node");
        assert_eq!(response.status(), 200);
        assert_eq!(server.agreed.await.expect("the server's view"), Some(NamedGroup::X25519));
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

    #[test]
    fn the_stream_offers_the_hybrid_group_first_with_or_without_certificate_checks() {
        for danger_accept_invalid_certs in [false, true] {
            let config = tls(danger_accept_invalid_certs).expect("a config");
            let groups: Vec<_> = config.crypto_provider().kx_groups.iter().map(|group| group.name()).collect();
            assert_eq!(groups.first(), Some(&NamedGroup::X25519MLKEM768), "{danger_accept_invalid_certs}");
            assert!(groups.contains(&NamedGroup::X25519), "an earlier release still links");
        }
    }

    /// The operator's stream over a TLS front on `provider`: the key exchange it agreed on.
    async fn stream_through(front: &TlsFront, provider: Arc<rustls::crypto::CryptoProvider>) -> Option<NamedGroup> {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let plain = format!("ws://{}", listener.local_addr().expect("an address"));
        let operator = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.expect("a connection");
            let mut ws = accept_async(tcp).await.expect("a handshake");
            let _ = ws.next().await;
        });
        let (url, relay) = front.relay_on(&plain, provider).await;
        let connector = Connector::Rustls(tls(true).expect("a config"));
        let (ws, _) =
            connect_async_tls_with_config(url.as_str(), None, false, Some(connector)).await.expect("a stream");
        let agreed = agreed_key_exchange(ws.get_ref());
        drop(ws);
        let _ = operator.await;
        relay.abort();
        agreed
    }

    #[tokio::test]
    async fn a_stream_on_a_classical_exchange_raises_peer_tls_classical_once_until_it_is_hybrid_again() {
        let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
        let (front, peer) = (TlsFront::new(), "https://operator.example");
        let mut copied =
            Chain::new(CheckpointDomain { chain_id: 31_337, vault: AccountId([7; 20]) }, AccountId([1; 20]));
        for _ in 0..2 {
            let agreed = stream_through(&front, classical()).await;
            assert_eq!(agreed, Some(NamedGroup::X25519), "an earlier release still links");
            copied.key_exchange(peer, agreed);
        }
        let alert = alerts.try_recv().expect("a Warning");
        assert_eq!(alert["alert"], "peer_tls_classical");
        assert_eq!((alert["level"].as_str(), alert["peer"].as_str()), ("WARN", peer));
        assert!(alerts.try_recv().is_err(), "one Warning for the episode, not one a stream");

        for _ in 0..2 {
            let agreed = stream_through(&front, provider()).await;
            assert_eq!(agreed, Some(NamedGroup::X25519MLKEM768));
            copied.key_exchange(peer, agreed);
        }
        let resolution = resolved.try_recv().expect("a resolution");
        assert_eq!(resolution["alert_resolved"], "peer_tls_classical");
        assert_eq!(resolution["peer"], peer);
        assert!(resolved.try_recv().is_err(), "one resolution, not one a stream");
        assert!(alerts.try_recv().is_err(), "nothing raised on a hybrid stream");
    }

    #[tokio::test]
    async fn a_restarted_follower_resolves_an_episode_an_earlier_process_left_open() {
        let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
        let (front, peer) = (TlsFront::new(), "https://operator.example");
        // A fresh copy's chain, as after a restart, whose first stream is hybrid.
        let mut copied =
            Chain::new(CheckpointDomain { chain_id: 31_337, vault: AccountId([7; 20]) }, AccountId([1; 20]));
        for _ in 0..2 {
            copied.key_exchange(peer, stream_through(&front, provider()).await);
        }
        let resolution = resolved.try_recv().expect("a resolution for whatever episode was left open");
        assert_eq!((resolution["alert_resolved"].as_str(), resolution["peer"].as_str()), ("peer_tls_classical", peer));
        assert!(resolved.try_recv().is_err(), "once a process, not once a stream");
        assert!(alerts.try_recv().is_err());
    }
}
