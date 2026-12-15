//! The hybrid rule. Each signature the enclave makes over a 32-byte digest `d` is a pair: a
//! recoverable secp256k1 ECDSA signature over `d`, and an ML-DSA-65 signature (FIPS 204, the pure
//! variant with an empty context) over `engine.hybrid.v1 ‖ d`. A verifier accepts only when both
//! verify against an identity it fixed before it read the answer: an address and an ML-DSA-65 public
//! key. It checks ECDSA first, so a flaw that makes the ML-DSA check accept a forgery still leaves the
//! ECDSA check standing.
//!
//! Whether the ML-DSA half is required follows from the identity the verifier holds, never from the
//! answer: an answer whose ML-DSA signature was stripped is refused, not read as classical. An
//! identity without an ML-DSA key exists only for the alpha deployment, whose releases attest the
//! address alone, and only where a caller configured for it asks for it by name
//! (`Signer::classical_only`); nothing an attestation or an answer carries selects it.
//!
//! The PQ key id, which an attestation bundle binds, is keccak-256 of the 1,952-byte public key. Keys
//! and ML-DSA signatures travel as standard base64 with padding; ECDSA signatures stay `0x` hex.
//! Every check runs RustCrypto's `ml-dsa`, pinned exactly, so the node, the CLI and the browser reach
//! the same verdict on the same bytes.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use k256::ecdsa::signature::hazmat::PrehashVerifier;
use k256::ecdsa::{RecoveryId, Signature, VerifyingKey};
use ml_dsa::{EncodedVerifyingKey, MlDsa65};
use sha3::{Digest, Keccak256};

use crate::Error;

/// The domain the ML-DSA half signs under, before the digest.
pub const HYBRID_TAG: &[u8] = b"engine.hybrid.v1";
/// An ML-DSA-65 public key's length.
pub const PQ_PUBLIC_KEY_BYTES: usize = 1952;
/// An ML-DSA-65 signature's length.
pub const PQ_SIGNATURE_BYTES: usize = 3309;
/// An ML-DSA-65 signature's length in standard base64 with padding.
const PQ_SIGNATURE_BASE64_CHARS: usize = PQ_SIGNATURE_BYTES.div_ceil(3) * 4;
/// The length of the message the ML-DSA half signs: the tag, then the 32-byte digest.
const PQ_MESSAGE_BYTES: usize = 48;
const _: () = assert!(HYBRID_TAG.len() + 32 == PQ_MESSAGE_BYTES, "the tag and digest fill the message");

/// An ML-DSA-65 public key: its encoding, the key expanded for verification, and its PQ key id.
#[derive(Clone)]
pub struct PqPublicKey {
    encoded: Vec<u8>,
    key: ml_dsa::VerifyingKey<MlDsa65>,
    id: [u8; 32],
}

/// The identity an answer must be signed by, which a verifier fixes before it reads the answer: an
/// enclave's address and, unless the caller asked for the legacy path by name, its ML-DSA-65 key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signer {
    address: [u8; 20],
    pq: Option<PqPublicKey>,
}

/// The ML-DSA check: RustCrypto's in every build, and a stand-in in the tests that show the ECDSA
/// half is required on its own.
pub(crate) trait PqVerifier {
    /// Whether `signature` is `key`'s over `message`.
    fn verify(&self, key: &PqPublicKey, message: &[u8], signature: &[u8]) -> bool;
}

/// RustCrypto's ML-DSA-65, pure, with an empty context.
struct MlDsa65Verifier;

impl PartialEq for PqPublicKey {
    /// Keys are equal when their encodings are.
    fn eq(&self, other: &Self) -> bool {
        self.encoded == other.encoded
    }
}

impl Eq for PqPublicKey {}

impl fmt::Debug for PqPublicKey {
    /// The key's id, which names it in a log line without its 1,952 bytes.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PqPublicKey(0x{})", hex::encode(self.id))
    }
}

impl PqVerifier for MlDsa65Verifier {
    /// FIPS 204's ML-DSA.Verify with an empty context; a signature that does not decode does not
    /// verify.
    fn verify(&self, key: &PqPublicKey, message: &[u8], signature: &[u8]) -> bool {
        ml_dsa::Signature::<MlDsa65>::try_from(signature)
            .is_ok_and(|signature| key.key.verify_with_context(message, &[], &signature))
    }
}

impl PqPublicKey {
    /// The key whose encoding is `bytes`. FIPS 204's encoding has no invalid values, so any 1,952
    /// bytes are a key.
    /// Error cases:
    /// - `bytes` is not 1,952 bytes long
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let encoded = EncodedVerifyingKey::<MlDsa65>::try_from(bytes).map_err(|_| Error::MalformedPqKey)?;
        Ok(Self {
            encoded: bytes.to_vec(),
            key: ml_dsa::VerifyingKey::decode(&encoded),
            id: Keccak256::digest(bytes).into(),
        })
    }

    /// The key `text` holds, in standard base64 with padding, as `/v1/attestation` serves it.
    /// Error cases:
    /// - `text` is not canonical standard base64, or not of 1,952 bytes
    pub fn from_base64(text: &str) -> Result<Self, Error> {
        Self::from_bytes(&BASE64.decode(text.trim()).map_err(|_| Error::MalformedPqKey)?)
    }

    /// The key's 1,952-byte encoding.
    pub fn as_bytes(&self) -> &[u8] {
        &self.encoded
    }

    /// The key's encoding in standard base64 with padding.
    pub fn to_base64(&self) -> String {
        BASE64.encode(&self.encoded)
    }

    /// The PQ key id: keccak-256 of the encoding.
    pub fn key_id(&self) -> [u8; 32] {
        self.id
    }
}

impl Signer {
    /// An enclave's hybrid identity: answers verify only with both signatures.
    pub fn hybrid(address: [u8; 20], pq: PqPublicKey) -> Self {
        Self { address, pq: Some(pq) }
    }

    /// The alpha deployment's identity, whose answers carry only ECDSA. Only a caller configured for
    /// the alpha takes it; nothing an attestation or an answer carries selects it.
    pub fn classical_only(address: [u8; 20]) -> Self {
        Self { address, pq: None }
    }

    /// The address the ECDSA half must recover.
    pub fn address(&self) -> [u8; 20] {
        self.address
    }

    /// The key the ML-DSA half must verify under; `None` only for a classical-only identity.
    pub fn pq_key(&self) -> Option<&PqPublicKey> {
        self.pq.as_ref()
    }
}

/// The message the ML-DSA half signs for `digest`: `engine.hybrid.v1 ‖ digest`.
pub fn pq_message(digest: &[u8; 32]) -> [u8; PQ_MESSAGE_BYTES] {
    let mut message = [0; PQ_MESSAGE_BYTES];
    message[..HYBRID_TAG.len()].copy_from_slice(HYBRID_TAG);
    message[HYBRID_TAG.len()..].copy_from_slice(digest);
    message
}

/// An ML-DSA signature as an answer carries it: standard base64 with padding.
pub fn encode_pq_signature(signature: &[u8]) -> String {
    BASE64.encode(signature)
}

/// The bytes of an ML-DSA-65 signature `encode_pq_signature` spelt, as a contract's calldata takes them.
/// Error cases:
/// - `pq` is not 3,309 bytes in standard padded base64
pub fn decode_pq_signature(pq: &str) -> Result<Vec<u8>, Error> {
    Some(pq)
        .filter(|text| text.len() == PQ_SIGNATURE_BASE64_CHARS)
        .and_then(|text| BASE64.decode(text).ok())
        .filter(|bytes| bytes.len() == PQ_SIGNATURE_BYTES)
        .ok_or(Error::MalformedPqSignature)
}

/// Checks that `ecdsa` (`0x` hex) and `pq` (base64) are `signer`'s over `digest`: ECDSA first, then
/// ML-DSA under the signer's key. A classical-only signer reads no `pq`.
/// Error cases:
/// - the ECDSA signature is malformed, or not the signer's address's over `digest`
/// - the signer carries an ML-DSA key and `pq` is absent, is not 3,309 bytes of base64, or is not that
///   key's signature over `engine.hybrid.v1 ‖ digest`
pub fn verify_hybrid(signer: &Signer, digest: &[u8; 32], ecdsa: &str, pq: Option<&str>) -> Result<(), Error> {
    verify_with(&MlDsa65Verifier, signer, digest, ecdsa, pq)
}

/// `verify_hybrid` with `verifier` as the ML-DSA check.
/// Error cases:
/// - see `verify_hybrid`
pub(crate) fn verify_with(
    verifier: &impl PqVerifier,
    signer: &Signer,
    digest: &[u8; 32],
    ecdsa: &str,
    pq: Option<&str>,
) -> Result<(), Error> {
    check_ecdsa(&signer.address, digest, ecdsa)?;
    let Some(key) = &signer.pq else { return Ok(()) };
    check_pq_with(verifier, key, digest, pq.ok_or(Error::MissingPqSignature)?)
}

/// Checks the ML-DSA half alone: that `pq` (base64) is `key`'s signature over `engine.hybrid.v1 ‖ digest`.
/// For a chain point whose elements each carry an ECDSA signature its verifier checks apart, as a log's
/// `pq` seal over the commands before it.
/// Error cases:
/// - `pq` is not 3,309 bytes of base64, or not that key's signature
pub fn verify_pq(key: &PqPublicKey, digest: &[u8; 32], pq: &str) -> Result<(), Error> {
    check_pq_with(&MlDsa65Verifier, key, digest, pq)
}

/// `verify_pq` with `verifier` as the ML-DSA check.
/// Error cases:
/// - see `verify_pq`
fn check_pq_with(verifier: &impl PqVerifier, key: &PqPublicKey, digest: &[u8; 32], pq: &str) -> Result<(), Error> {
    let signature = decode_pq_signature(pq)?;
    if verifier.verify(key, &pq_message(digest), &signature) { Ok(()) } else { Err(Error::WrongPqSigner) }
}

/// Checks that `signature` is `signer`'s ECDSA signature over `digest`.
/// Error cases:
/// - the signature is not `0x` and 65 bytes of hex, `v` is not 27 or 28, or `r` or `s` is out of
///   range
/// - it recovers no key, or another key than the signer's
pub(crate) fn check_ecdsa(signer: &[u8; 20], digest: &[u8; 32], signature: &str) -> Result<(), Error> {
    let mut bytes = [0u8; 65];
    let hex = signature.strip_prefix("0x").ok_or(Error::MalformedSignature)?;
    hex::decode_to_slice(hex, &mut bytes).map_err(|_| Error::MalformedSignature)?;
    let recovery_id = match bytes[64] {
        v @ (27 | 28) => RecoveryId::from_byte(v - 27).ok_or(Error::MalformedSignature)?,
        _ => return Err(Error::MalformedSignature),
    };
    let ecdsa = Signature::from_slice(&bytes[..64]).map_err(|_| Error::MalformedSignature)?;
    let key = VerifyingKey::recover_from_prehash(digest, &ecdsa, recovery_id).map_err(|_| Error::WrongSigner)?;
    key.verify_prehash(digest, &ecdsa).map_err(|_| Error::WrongSigner)?;
    if address(&key) != *signer {
        return Err(Error::WrongSigner);
    }
    Ok(())
}

/// The EVM address of `key`: the last 20 bytes of keccak-256 over the uncompressed point.
pub(crate) fn address(key: &VerifyingKey) -> [u8; 20] {
    let point = key.to_sec1_point(false);
    let hash = Keccak256::digest(&point.as_bytes()[1..]);
    hash[12..].try_into().expect("keccak-256 has 32 bytes")
}

#[cfg(test)]
mod tests;
