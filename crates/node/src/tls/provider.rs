//! The crypto provider under every TLS connection the node and its tools make or accept: aws-lc-rs,
//! the only rustls provider with the X25519MLKEM768 key exchange, which combines X25519 and ML-KEM-768
//! so a recorded session stays private unless both fall. Certificates stay ECDSA, as the web PKI
//! issues them.

use std::sync::Arc;

use rustls::crypto::CryptoProvider;
use rustls::crypto::aws_lc_rs::{self, kx_group};

/// For connections with third parties and browsers: X25519MLKEM768 first, with a key share for it,
/// then X25519, P-256 and P-384, so a venue, a provider or a browser without ML-KEM still connects.
/// The order is the provider's default under rustls's `prefer-post-quantum` feature, which reqwest's
/// own clients take too.
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(aws_lc_rs::default_provider())
}

/// For the operator's tools reaching a node, `engine admin` and `engine ct-watch`: X25519MLKEM768 alone,
/// so a peer that cannot take it is refused. Links between nodes take `provider` instead while a rotation
/// set may mix releases from before and after hybrid TLS (`standby::tls`).
pub(crate) fn hybrid_only() -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider { kx_groups: vec![kx_group::X25519MLKEM768], ..aws_lc_rs::default_provider() })
}

#[cfg(test)]
pub(crate) mod tests;
