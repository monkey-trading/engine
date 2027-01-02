//! What `/v1/attestation` serves, and the bundle its quote binds. The node builds both; a
//! verifier reads them back, so the two share this one definition.
//!
//! A release attests bundle v3, which binds the enclave's hybrid identity and its encryption key. The bundle holds
//! the enclave's address, the PQ key id of its ML-DSA-65 key, and the key id of the X-Wing key that clients wrap their
//! requests to (`engine_wire::wrap`). The attestation serves both public keys beside the bundle.
//!
//! An earlier release attests bundle v2, which binds the identity alone. A v2 bundle still verifies, so the
//! attestations of earlier releases' checkpoint signers still check. A client that wraps rejects a v2 bundle, because
//! it identifies no key to wrap to.
//!
//! Bundle v1 binds the address alone. It decodes only so that a verifier can name it, and no verifier accepts one. A
//! server therefore cannot serve an earlier v1 attestation of an address to drop the ML-DSA half.

use anyhow::{Context as _, bail, ensure};
use engine_wire::PqPublicKey;
use engine_wire::wrap::EncryptionKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// The domain tag of a bundle that binds the address alone, which a release from before the hybrid
/// identity attests.
const BUNDLE_TAG_V1: &[u8] = b"engine.attestation.v1";
/// The domain tag of a bundle that binds the hybrid identity alone, which a release from before the encryption key
/// attests.
const BUNDLE_TAG_V2: &[u8] = b"engine.attestation.v2";
/// The domain tag of a bundle that binds the hybrid identity and the encryption key.
const BUNDLE_TAG_V3: &[u8] = b"engine.attestation.v3";

/// What a mock quote starts with, before the report data.
pub const MOCK_QUOTE_MARKER: &[u8] = b"MOCK-ATTESTATION-NOT-A-TEE:";

/// What an attestation vouches for. Its encoding is the domain tag followed by each field, at fixed
/// widths and in this order, then for v2 and v3 the PQ key id, and for v3 the encryption key's id; report data
/// bytes 0..32 are the SHA-256 of that encoding, and bytes 32..64 are reserved as zero.
#[derive(Clone, Debug)]
pub struct AttestationBundle {
    /// The enclave signing key's EVM address.
    pub enclave_address: [u8; 20],
    /// SHA-256 of the config file the node loaded.
    pub config_sha256: [u8; 32],
    /// SHA-256 of the API certificate's DER SubjectPublicKeyInfo.
    pub tls_public_key_sha256: [u8; 32],
    /// The enclave's ML-DSA-65 key, which a v2 or v3 bundle binds by its id; `None` for a v1 bundle.
    pub pq_public_key: Option<PqPublicKey>,
    /// The enclave's encryption key, which a v3 bundle binds by its id; `None` for a v1 or v2 bundle. A bundle
    /// with an encryption key has an ML-DSA key too.
    pub encryption_key: Option<EncryptionKey>,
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
    /// The enclave's X-Wing encryption key, standard base64, whose id a v3 bundle binds; absent beside a v1 or v2
    /// bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption_key: Option<String>,
    /// The bundle's encoding, hex: a verifier checks that its SHA-256 is report data bytes 0..32
    /// and reads the fields above from it.
    pub bundle: String,
    pub report_data: String,
    /// Hardware quote (TDX quote or SEV-SNP report), hex.
    pub quote: String,
}

impl Attestation {
    /// Returns the bundle this attestation serves, decoded with the keys it serves beside it. Whether the report data
    /// binds the bundle, and whether a quote vouches for the report data, is the caller's to check.
    /// Error cases:
    /// - the served ML-DSA key is not base64 of 1,952 bytes, or the served encryption key not base64 of an X-Wing key
    /// - the bundle is not hex, or does not decode with the served keys (see `AttestationBundle::decode`)
    pub fn served_bundle(&self) -> anyhow::Result<AttestationBundle> {
        let pq_public_key =
            self.pq_public_key.as_deref().map(PqPublicKey::from_base64).transpose().context("the served ML-DSA key")?;
        let encryption_key = self
            .encryption_key
            .as_deref()
            .map(EncryptionKey::from_base64)
            .transpose()
            .context("the served encryption key")?;
        let bundle = hex::decode(self.bundle.trim_start_matches("0x")).context("the served bundle is not hex")?;
        AttestationBundle::decode(&bundle, pq_public_key, encryption_key)
            .context("the served bundle is not an attestation bundle")
    }
}

impl AttestationBundle {
    /// Returns the bundle's bytes: the tag, the enclave address, the config hash and the TLS key hash. A v2 or v3
    /// bundle then holds the PQ key id of the enclave's ML-DSA key. A v3 bundle then holds the id of its encryption
    /// key.
    pub fn encode(&self) -> Vec<u8> {
        let pq_key_id = self.pq_public_key.as_ref().map(PqPublicKey::key_id);
        let encryption_key_id = self.encryption_key.as_ref().map(EncryptionKey::key_id);
        // Every bundle the node builds with an encryption key is built from an enclave key, which holds an ML-DSA key
        // too, so a bundle with the one and not the other is a defect, never input.
        assert!(
            encryption_key_id.is_none() || pq_key_id.is_some(),
            "a bundle with an encryption key binds an ML-DSA key too"
        );
        let tag = match (pq_key_id, encryption_key_id) {
            (Some(_), Some(_)) => BUNDLE_TAG_V3,
            (Some(_), None) => BUNDLE_TAG_V2,
            (None, _) => BUNDLE_TAG_V1,
        };
        let mut bytes =
            [tag, &self.enclave_address[..], &self.config_sha256[..], &self.tls_public_key_sha256[..]].concat();
        bytes.extend(pq_key_id.iter().flatten());
        bytes.extend(encryption_key_id.iter().flatten());
        bytes
    }

    /// Parses `bytes` as an encoded bundle, with `pq_public_key` and `encryption_key` the keys the attestation
    /// serves beside it.
    /// Error cases:
    /// - the bytes are not a v1, v2 or v3 bundle
    /// - a bundle comes without a key it binds, or with another key than the one whose id it binds
    /// - a bundle comes with a key it does not bind
    pub fn decode(
        bytes: &[u8],
        pq_public_key: Option<PqPublicKey>,
        encryption_key: Option<EncryptionKey>,
    ) -> anyhow::Result<Self> {
        let (rest, version) = [(BUNDLE_TAG_V3, 3), (BUNDLE_TAG_V2, 2), (BUNDLE_TAG_V1, 1)]
            .into_iter()
            .find_map(|(tag, version)| bytes.strip_prefix(tag).map(|rest| (rest, version)))
            .ok_or_else(|| anyhow::anyhow!("the bundle starts with no attestation bundle tag"))?;
        let expected = 20 + 32 + 32 + 32 * (version - 1);
        ensure!(rest.len() == expected, "the bundle is {} bytes after its tag, not {expected}", rest.len());
        let (enclave_address, rest) = rest.split_at(20);
        let (config_sha256, rest) = rest.split_at(32);
        let (tls_public_key_sha256, rest) = rest.split_at(32);
        let (pq_key_id, encryption_key_id) = match version {
            1 => (None, None),
            2 => (Some(rest), None),
            _ => {
                let (pq, encryption) = rest.split_at(32);
                (Some(pq), Some(encryption))
            }
        };
        served_as_bound("ML-DSA key", pq_public_key.as_ref().map(PqPublicKey::key_id), pq_key_id)?;
        served_as_bound("encryption key", encryption_key.as_ref().map(EncryptionKey::key_id), encryption_key_id)?;
        Ok(Self {
            enclave_address: enclave_address.try_into()?,
            config_sha256: config_sha256.try_into()?,
            tls_public_key_sha256: tls_public_key_sha256.try_into()?,
            pq_public_key,
            encryption_key,
        })
    }

    /// The 64 bytes a quote binds: the SHA-256 of the encoding, then 32 reserved zero bytes.
    pub fn report_data(&self) -> [u8; 64] {
        let mut report_data = [0u8; 64];
        report_data[..32].copy_from_slice(&Sha256::digest(self.encode()));
        report_data
    }
}

/// Rejects a `what` the attestation serves that its bundle does not bind as `bound`, the id the bundle holds: one
/// served whose id is not `bound`, one the bundle binds and the attestation does not serve, or one served that the
/// bundle binds no id for.
/// Error cases:
/// - as above
fn served_as_bound(what: &str, served: Option<[u8; 32]>, bound: Option<&[u8]>) -> anyhow::Result<()> {
    match (served, bound) {
        (Some(served), Some(bound)) => ensure!(
            served[..] == *bound,
            "the served {what} is not the one the bundle binds: its id is 0x{}, the bundle's 0x{}",
            hex::encode(served),
            hex::encode(bound)
        ),
        (None, Some(_)) => bail!("the bundle binds an {what}, and the attestation serves none"),
        (Some(_), None) => bail!("the attestation serves an {what}, and its bundle binds none"),
        (None, None) => {}
    }
    Ok(())
}
