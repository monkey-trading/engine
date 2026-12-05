//! The identities the crate's tests sign as: the ECDSA half by RFC 6979, as the node writes it, and
//! the ML-DSA half by FIPS 204's deterministic variant, so a test signs the same bytes on every run.

use k256::ecdsa::SigningKey;
use ml_dsa::{ExpandedSigningKey, MlDsa65, Seed};

use crate::hybrid::address;
use crate::{PqPublicKey, Signer, encode_pq_signature, pq_message};

/// An ECDSA key whose scalar is 32 bytes of one value, and an ML-DSA-65 key whose seed is.
pub(crate) struct TestKey {
    pub ecdsa: SigningKey,
    pub pq: ExpandedSigningKey<MlDsa65>,
}

impl TestKey {
    /// The identity both of whose secrets are 32 bytes of `byte`.
    pub fn new(byte: u8) -> Self {
        Self {
            ecdsa: SigningKey::from_slice(&[byte; 32]).expect("a valid scalar"),
            pq: ExpandedSigningKey::from_seed(&Seed::from([byte; 32])),
        }
    }

    /// The ECDSA key's address.
    pub fn address(&self) -> [u8; 20] {
        address(self.ecdsa.verifying_key())
    }

    /// The ML-DSA key's public half.
    pub fn pq_public(&self) -> PqPublicKey {
        PqPublicKey::from_bytes(&self.pq.verifying_key().encode()).expect("an encoded key")
    }

    /// The hybrid identity a verifier holds for this key.
    pub fn signer(&self) -> Signer {
        Signer::hybrid(self.address(), self.pq_public())
    }

    /// The recoverable ECDSA signature over `digest`, as the node writes it.
    pub fn sign_ecdsa(&self, digest: [u8; 32]) -> String {
        let (signature, recovery_id) = self.ecdsa.sign_prehash_recoverable(&digest);
        format!("0x{}{:02x}", hex::encode(signature.to_bytes()), 27 + recovery_id.to_byte())
    }

    /// The ML-DSA signature over `engine.hybrid.v1 ‖ digest`, in base64.
    pub fn sign_pq(&self, digest: [u8; 32]) -> String {
        let signature = self.pq.sign_deterministic(&pq_message(&digest), &[]).expect("an empty context");
        encode_pq_signature(&signature.encode())
    }
}
