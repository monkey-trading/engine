//! The ML-DSA-65 half of the operator's hybrid signature, from `V108`. An admin command's digest `d` is signed
//! twice: by the operator's secp256k1 key over `d`, as from `V8`, and by its ML-DSA-65 key (FIPS 204, the pure
//! variant with an empty context) over `engine.hybrid.v1 ‖ d`. The log records the ML-DSA key's id, keccak-256 of
//! its 1,952-byte public key, and each command carries the key itself beside its signature (`PqAuth`), so the
//! engine verifies under a key whose id it holds and never under one a command names.
//!
//! Verification runs RustCrypto's `ml-dsa`, pinned exactly, so every replay reaches the same verdict on the same
//! bytes. Keys and signatures travel as standard base64 with padding.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use ml_dsa::{EncodedVerifyingKey, MlDsa65};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha3::{Digest, Keccak256};

use crate::eip712::B256;

/// The domain the ML-DSA half signs under, before the digest.
pub const HYBRID_TAG: &[u8] = b"engine.hybrid.v1";
/// An ML-DSA-65 public key's length.
pub const PQ_PUBLIC_KEY_BYTES: usize = 1952;
/// An ML-DSA-65 signature's length.
pub const PQ_SIGNATURE_BYTES: usize = 3309;
/// The length of the message the ML-DSA half signs: the tag, then the 32-byte digest.
const PQ_MESSAGE_BYTES: usize = 48;
const _: () = assert!(HYBRID_TAG.len() + 32 == PQ_MESSAGE_BYTES, "the tag and digest fill the message");

/// An ML-DSA-65 public key's 1,952-byte encoding, standard base64 in JSON. FIPS 204's encoding has no invalid
/// values, so any 1,952 bytes are a key.
#[derive(Clone, PartialEq, Eq)]
pub struct PqPublicKey(Box<[u8]>);

/// An ML-DSA-65 signature's 3,309 bytes, standard base64 in JSON.
#[derive(Clone, PartialEq, Eq)]
pub struct PqSignature(Box<[u8]>);

/// The ML-DSA-65 half of a hybrid signature: the signer's public key, which must be the one whose id the verifier
/// holds, and its signature over `engine.hybrid.v1 ‖ d`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PqAuth {
    pub public_key: PqPublicKey,
    pub signature: PqSignature,
}

/// The ML-DSA check: RustCrypto's in every build, and a stand-in in the tests that show the ECDSA half is
/// required on its own.
pub(crate) trait PqVerifier {
    /// Whether `signature` is `key`'s over `message`.
    fn verify(&self, key: &PqPublicKey, message: &[u8], signature: &PqSignature) -> bool;
}

/// RustCrypto's ML-DSA-65, pure, with an empty context.
pub(crate) struct MlDsa65Verifier;

impl fmt::Debug for PqPublicKey {
    /// The key's id, which names it without its 1,952 bytes.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PqPublicKey({})", self.key_id())
    }
}

impl fmt::Debug for PqSignature {
    /// Its length alone.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PqSignature({} bytes)", self.0.len())
    }
}

impl Serialize for PqPublicKey {
    /// Standard base64 with padding.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&BASE64.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for PqPublicKey {
    /// Canonical standard base64 of 1,952 bytes.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let bytes = decode_exact(&String::deserialize(deserializer)?, PQ_PUBLIC_KEY_BYTES)
            .ok_or_else(|| D::Error::custom("not base64 of a 1952-byte ML-DSA-65 public key"))?;
        Ok(Self(bytes))
    }
}

impl Serialize for PqSignature {
    /// Standard base64 with padding.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&BASE64.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for PqSignature {
    /// Canonical standard base64 of 3,309 bytes.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let bytes = decode_exact(&String::deserialize(deserializer)?, PQ_SIGNATURE_BYTES)
            .ok_or_else(|| D::Error::custom("not base64 of a 3309-byte ML-DSA-65 signature"))?;
        Ok(Self(bytes))
    }
}

impl PqVerifier for MlDsa65Verifier {
    /// FIPS 204's ML-DSA.Verify with an empty context; a signature that does not decode does not verify.
    fn verify(&self, key: &PqPublicKey, message: &[u8], signature: &PqSignature) -> bool {
        let Ok(encoded) = EncodedVerifyingKey::<MlDsa65>::try_from(&key.0[..]) else { return false };
        let key = ml_dsa::VerifyingKey::<MlDsa65>::decode(&encoded);
        ml_dsa::Signature::<MlDsa65>::try_from(&signature.0[..])
            .is_ok_and(|signature| key.verify_with_context(message, &[], &signature))
    }
}

impl PqPublicKey {
    /// The key whose encoding is `bytes`; `None` unless they are 1,952 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        (bytes.len() == PQ_PUBLIC_KEY_BYTES).then(|| Self(bytes.into()))
    }

    /// The key's 1,952-byte encoding.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The PQ key id: keccak-256 of the encoding.
    pub fn key_id(&self) -> B256 {
        B256::from(<[u8; 32]>::from(Keccak256::digest(&self.0)))
    }
}

impl PqSignature {
    /// The signature whose encoding is `bytes`; `None` unless they are 3,309 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        (bytes.len() == PQ_SIGNATURE_BYTES).then(|| Self(bytes.into()))
    }

    /// The signature's 3,309-byte encoding.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl PqAuth {
    /// Whether this is the ML-DSA-65 signature over `engine.hybrid.v1 ‖ digest` by the key whose id is `key_id`.
    pub fn verifies(&self, key_id: B256, digest: B256) -> bool {
        self.verifies_with(&MlDsa65Verifier, key_id, digest)
    }

    /// `verifies` with `verifier` as the ML-DSA check.
    pub(crate) fn verifies_with(&self, verifier: &impl PqVerifier, key_id: B256, digest: B256) -> bool {
        self.public_key.key_id() == key_id && verifier.verify(&self.public_key, &pq_message(digest), &self.signature)
    }
}

/// The message the ML-DSA half signs for `digest`: `engine.hybrid.v1 ‖ digest`.
pub fn pq_message(digest: B256) -> [u8; PQ_MESSAGE_BYTES] {
    let mut message = [0; PQ_MESSAGE_BYTES];
    message[..HYBRID_TAG.len()].copy_from_slice(HYBRID_TAG);
    message[HYBRID_TAG.len()..].copy_from_slice(digest.as_slice());
    message
}

/// The `len` bytes `text` holds in canonical standard base64 with padding, if it holds exactly that many.
fn decode_exact(text: &str, len: usize) -> Option<Box<[u8]>> {
    let bytes = BASE64.decode(text).ok()?;
    (bytes.len() == len).then(|| bytes.into_boxed_slice())
}

#[cfg(test)]
mod tests;
