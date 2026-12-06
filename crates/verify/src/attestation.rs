//! What `/v1/attestation` serves, and the bundle its quote binds. The node builds both; a
//! verifier reads them back, so the two share this one definition.
//!
//! A release attests bundle v2, which binds the enclave's hybrid identity: its address and the PQ key
//! id of its ML-DSA-65 key, whose public key the attestation serves beside it. Bundle v1, which binds
//! the address alone, is what the alpha deployment's releases attest. Whether a verifier takes one is
//! its deployment's to say (`Bundles`), never the served bundle's: every deployment but the alpha's
//! refuses it, so a server cannot serve an earlier v1 attestation of an address to drop the ML-DSA
//! half.

use anyhow::{bail, ensure};
use engine_wire::PqPublicKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// The domain tag of a bundle that binds the address alone, which a release from before the hybrid
/// identity attests.
const BUNDLE_TAG_V1: &[u8] = b"engine.attestation.v1";
/// The domain tag of a bundle that binds the hybrid identity.
const BUNDLE_TAG_V2: &[u8] = b"engine.attestation.v2";

/// What a mock quote starts with, before the report data.
pub const MOCK_QUOTE_MARKER: &[u8] = b"MOCK-ATTESTATION-NOT-A-TEE:";

/// Which attestation bundles a verifier takes, which the deployment it verifies for fixes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bundles {
    /// A v2 bundle alone, binding the enclave's ML-DSA key: every deployment but the alpha's.
    Hybrid,
    /// A v1 bundle too: the alpha deployment's, whose releases attest the address alone and whose
    /// answers verify with ECDSA alone. Only a verifier configured for the alpha takes this.
    AlphaClassical,
}

/// The refusal of a v1 bundle by a verifier that takes v2 alone (`Bundles::Hybrid`), which a caller names its own
/// setting for the alpha deployment on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClassicalBundle;

impl std::fmt::Display for ClassicalBundle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            "the attestation is a v1 bundle, which binds no ML-DSA key: only a verifier configured for the alpha \
             deployment takes one",
        )
    }
}

impl std::error::Error for ClassicalBundle {}

/// `error`, naming `setting` where it is a `ClassicalBundle` refusal: the caller's own setting for the alpha deployment,
/// a CLI flag, a config key or an argument.
pub fn naming_alpha_setting(error: anyhow::Error, setting: &str) -> anyhow::Error {
    if error.downcast_ref::<ClassicalBundle>().is_none() {
        return error;
    }
    error.context(format!("a v1 bundle verifies only with {setting}, which is for the alpha deployment alone"))
}

/// What an attestation vouches for. Its encoding is the domain tag followed by each field, at fixed
/// widths and in this order, then for v2 the PQ key id; report data bytes 0..32 are the SHA-256 of
/// that encoding, and bytes 32..64 are reserved as zero.
#[derive(Clone, Debug)]
pub struct AttestationBundle {
    /// The enclave signing key's EVM address.
    pub enclave_address: [u8; 20],
    /// SHA-256 of the config file the node loaded.
    pub config_sha256: [u8; 32],
    /// SHA-256 of the API certificate's DER SubjectPublicKeyInfo.
    pub tls_public_key_sha256: [u8; 32],
    /// The enclave's ML-DSA-65 key, which a v2 bundle binds by its id; `None` for a v1 bundle.
    pub pq_public_key: Option<PqPublicKey>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Attestation {
    pub provider: String,
    pub enclave_address: String,
    /// SHA-256 of the config file the node loaded, hex.
    pub config_sha256: String,
    /// SHA-256 of the API certificate's DER SubjectPublicKeyInfo, hex.
    pub tls_public_key_sha256: String,
    /// The enclave's ML-DSA-65 public key, standard base64, whose id a v2 bundle binds; absent beside
    /// a v1 bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_public_key: Option<String>,
    /// The bundle's encoding, hex: a verifier checks that its SHA-256 is report data bytes 0..32
    /// and reads the fields above from it.
    pub bundle: String,
    pub report_data: String,
    /// Hardware quote (TDX quote or SEV-SNP report), hex.
    pub quote: String,
}

impl AttestationBundle {
    /// The bundle's bytes: the tag, the enclave address, the config hash, the TLS key hash, and for
    /// v2, the bundle of an enclave with an ML-DSA key, its PQ key id.
    pub fn encode(&self) -> Vec<u8> {
        let pq_key_id = self.pq_public_key.as_ref().map(PqPublicKey::key_id);
        let tag = if pq_key_id.is_some() { BUNDLE_TAG_V2 } else { BUNDLE_TAG_V1 };
        let mut bytes =
            [tag, &self.enclave_address[..], &self.config_sha256[..], &self.tls_public_key_sha256[..]].concat();
        bytes.extend(pq_key_id.iter().flatten());
        bytes
    }

    /// Parses `bytes` as an encoded bundle, with `pq_public_key` the key the attestation serves
    /// beside it.
    /// Error cases:
    /// - the bytes are not a v1 or v2 bundle
    /// - a v2 bundle comes without a key, or with another key than the one whose id it binds
    /// - a v1 bundle comes with a key, which it does not bind
    pub fn decode(bytes: &[u8], pq_public_key: Option<PqPublicKey>) -> anyhow::Result<Self> {
        let (rest, v2) = match (bytes.strip_prefix(BUNDLE_TAG_V2), bytes.strip_prefix(BUNDLE_TAG_V1)) {
            (Some(rest), _) => (rest, true),
            (None, Some(rest)) => (rest, false),
            (None, None) => bail!("the bundle starts with neither attestation bundle tag"),
        };
        let expected = if v2 { 20 + 32 + 32 + 32 } else { 20 + 32 + 32 };
        ensure!(rest.len() == expected, "the bundle is {} bytes after its tag, not {expected}", rest.len());
        let (enclave_address, rest) = rest.split_at(20);
        let (config_sha256, rest) = rest.split_at(32);
        let (tls_public_key_sha256, pq_key_id) = rest.split_at(32);
        match (&pq_public_key, v2) {
            (Some(key), true) => ensure!(
                key.key_id()[..] == *pq_key_id,
                "the served ML-DSA key is not the one the bundle binds: its id is 0x{}, the bundle's 0x{}",
                hex::encode(key.key_id()),
                hex::encode(pq_key_id)
            ),
            (None, true) => bail!("the bundle binds an ML-DSA key, and the attestation serves none"),
            (Some(_), false) => bail!("the attestation serves an ML-DSA key, and its v1 bundle binds none"),
            (None, false) => {}
        }
        Ok(Self {
            enclave_address: enclave_address.try_into()?,
            config_sha256: config_sha256.try_into()?,
            tls_public_key_sha256: tls_public_key_sha256.try_into()?,
            pq_public_key,
        })
    }

    /// The 64 bytes a quote binds: the SHA-256 of the encoding, then 32 reserved zero bytes.
    pub fn report_data(&self) -> [u8; 64] {
        let mut report_data = [0u8; 64];
        report_data[..32].copy_from_slice(&Sha256::digest(self.encode()));
        report_data
    }
}
