//! The TLS connection `engine admin` makes to a node: TLS 1.3 with the X25519MLKEM768 key exchange alone, since
//! every node offers it, so a downgrade is refused (`tls::hybrid_only`); accepted only when the server's key
//! hashes to the pin the operator gives, the SHA-256 of its DER SubjectPublicKeyInfo that the
//! node's attestation carries. The node's certificate is self-signed, so the pin, not a CA, is what
//! makes it trustworthy.

use std::sync::Arc;

use anyhow::Context;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::version::TLS13;
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use webpki::EndEntityCert;

/// Accepts a server certificate only when its key hashes to `pin`.
#[derive(Debug)]
struct PinnedKey {
    pin: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedKey {
    /// Accepts the certificate when the SHA-256 of its SubjectPublicKeyInfo is the pin.
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let cert = EndEntityCert::try_from(end_entity).map_err(|e| rustls::Error::General(e.to_string()))?;
        let hash: [u8; 32] = Sha256::digest(cert.subject_public_key_info()).into();
        if hash != self.pin {
            return Err(rustls::Error::General("the node's TLS key is not the pinned one".into()));
        }
        Ok(ServerCertVerified::assertion())
    }

    /// Checks the handshake signature with the certificate's key.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    /// Checks the handshake signature with the certificate's key.
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    /// Every scheme the provider verifies.
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// Parses a pin: the TLS key hash in the node's attested bundle, 32 bytes in hex.
/// Error cases:
/// - not 32 bytes of hex, with or without `0x`
pub(crate) fn parse_pin(text: &str) -> Result<[u8; 32], String> {
    hex::decode(text.trim_start_matches("0x"))
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| "a pin is the TLS key hash in the node's attested bundle: 32 bytes in hex".to_owned())
}

/// A TLS 1.3 connection to `host`:`port` whose server key hashes to `pin`.
/// Error cases:
/// - `host` is not a hostname or an IP address
/// - the connection fails, or the handshake does, including when the key is not the pinned one
pub(crate) async fn connect(host: &str, port: u16, pin: [u8; 32]) -> anyhow::Result<TlsStream<TcpStream>> {
    let provider = crate::tls::hybrid_only();
    let verifier = Arc::new(PinnedKey { pin, provider: provider.clone() });
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .context("TLS protocol versions")?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    let name = ServerName::try_from(host.to_owned()).with_context(|| format!("{host} is not a host name"))?;
    let tcp = TcpStream::connect((host, port)).await?;
    Ok(TlsConnector::from(Arc::new(config)).connect(name, tcp).await?)
}

#[cfg(test)]
mod tests {
    use rcgen::{CertificateParams, KeyPair, PublicKeyData};
    use rustls::ServerConfig;
    use rustls::crypto::aws_lc_rs::{default_provider, kx_group};
    use rustls::pki_types::PrivatePkcs8KeyDer;
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    use super::*;

    /// A loopback node stand-in on `provider` with a self-signed key, serving one handshake: its port and
    /// the key's pin.
    async fn node(provider: Arc<CryptoProvider>) -> (u16, [u8; 32]) {
        let key = KeyPair::generate().expect("a key");
        let cert =
            CertificateParams::new(vec!["localhost".to_owned()]).expect("params").self_signed(&key).expect("a cert");
        let pin = Sha256::digest(key.subject_public_key_info()).into();
        let config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS13])
            .expect("TLS 1.3")
            .with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], PrivatePkcs8KeyDer::from(key.serialize_der()).into())
            .expect("a server config");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.expect("a connection");
            let _ = TlsAcceptor::from(Arc::new(config)).accept(tcp).await;
        });
        (port, pin)
    }

    #[tokio::test]
    async fn the_admin_client_connects_on_the_hybrid_group_and_refuses_a_node_without_it() {
        let (port, pin) = node(crate::tls::provider()).await;
        let stream = connect("127.0.0.1", port, pin).await.expect("a handshake with a node that offers ML-KEM");
        let agreed = stream.get_ref().1.negotiated_key_exchange_group().map(|group| group.name());
        assert_eq!(agreed, Some(rustls::NamedGroup::X25519MLKEM768));

        let classical = Arc::new(CryptoProvider { kx_groups: vec![kx_group::X25519], ..default_provider() });
        let (port, pin) = node(classical).await;
        assert!(connect("127.0.0.1", port, pin).await.is_err(), "the right pin, but no hybrid group");
    }
}
