//! What binds a successor to its own enclave where no registered standby key does. Every enclave that
//! asks for the keys signs its request with its release's standby key (`standby_key`), which only that
//! enclave holds, sealed for that release. The holder takes the key as the successor's when the
//! schedule lists it as the turn's member's promotable standby key, or when an admission names it,
//! signed by the key that answers for the successor: the turn's admin key, the operator the registry
//! names while rotation is on, or the operator key the holder's log records while rotation is off
//! (`predecessor::assignment::ensure_requester`). An admission is EIP-712 typed data under the
//! deployment's domain, which `engine admin sign-admission` writes and the successor reads from
//! `ADMISSION_FILE` in its sealing directory. It names the standby key's address and its ML-DSA-65 key's id
//! (`HandoverAdmission` v2), so the admitting signature binds both halves of the key it admits. An admitting key
//! with an ML-DSA-65 key, as the operator's is once its log records the key's id, signs the same digest with it
//! too (`hybrid`), and the holder requires that half of such a key. The host carries the file, and can only
//! withhold it: it names a key no other enclave holds.
//!
//! An admission from before the ML-DSA-65 id names the address alone. A successor sends one only for the one
//! upgrade from a holder from before hybrid signatures (`signatures`), which reads no other, and a holder with
//! them refuses it.

use std::path::Path;
use std::sync::Arc;

use alloy::primitives::{Address, B256};
use alloy::sol;
use alloy::sol_types::SolStruct;
use anyhow::{Context, ensure};
use engine_core::eip712::{self, Signature};
use engine_core::hybrid::PqAuth;
use engine_core::types::AccountId;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::admin::AdminSigner;
use crate::admin::ledger::typed_digest;

use crate::config::NodeConfig;
use crate::handover::Signatures;
use crate::handover::messages::StandbySignature;
use crate::log::CheckpointDomain;
use crate::standby_key::StandbyKeys;

/// The admission's file in the successor's sealing directory.
pub(crate) const ADMISSION_FILE: &str = "handover-admission.json";

sol! {
    /// The operator's admission of the enclave that holds `key`, whose ML-DSA-65 key's id is `pqKeyId`, as a
    /// successor running `release`.
    struct HandoverAdmission {
        address key;
        bytes32 pqKeyId;
        bytes32 release;
    }
}

/// The admission from before the ML-DSA-65 id, which a holder from before hybrid signatures takes.
mod classical {
    alloy::sol! {
        /// The operator's admission of the enclave that holds `key` as a successor running `release`.
        struct HandoverAdmission {
            address key;
            bytes32 release;
        }
    }
}

/// An admission of the enclave holding `key` as a successor running `release`, and its signature.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Admission {
    /// The successor enclave's standby key for `release`.
    pub key: AccountId,
    /// The id of the standby key's ML-DSA-65 key: absent from an admission from before it, which only a holder
    /// from before hybrid signatures takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_key_id: Option<B256>,
    /// The successor's release: the keccak of its launch measurement and config hash.
    pub release: B256,
    /// The signature of the key that answers for the successor, over `digest`.
    pub signature: Signature,
    /// The ML-DSA-65 half of that key's signature over the same digest, for a key that has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq: Option<PqAuth>,
}

/// What binds a successor's request to its own enclave: its release's standby keys, which sign the
/// request, and the admission naming them, if one was given.
pub(crate) struct Requester {
    pub key: Arc<StandbyKeys>,
    pub admission: Option<Admission>,
}

impl Requester {
    /// The standby key's hybrid signature over a handover or secrets request's report data, which binds the key
    /// and its ML-DSA-65 key's id (`member_digest`, `signatures::standby_report_data`).
    /// Error cases:
    /// - AWS-LC fails to sign
    pub(crate) fn sign_request(
        &self,
        domain: CheckpointDomain,
        request: &[u8; 64],
    ) -> anyhow::Result<StandbySignature> {
        let signed = self.key.sign_hybrid(super::member_digest(domain, request))?;
        Ok(StandbySignature {
            key: self.key.address(),
            pq_public_key: self.key.pq_public_key().to_base64(),
            signature: signed.ecdsa,
            pq_signature: signed.pq,
        })
    }

    /// The standby key's ECDSA signature alone over a request's report data, for a holder from before hybrid
    /// signatures (`signatures`).
    #[expect(clippy::disallowed_methods, reason = "the one upgrade from a holder from before hybrid member messages")]
    pub(crate) fn sign_classical(&self, domain: CheckpointDomain, request: &[u8; 64]) -> Signature {
        self.key.sign(super::member_digest(domain, request))
    }

    /// The admission a request in `signatures` carries: one naming the key's ML-DSA-65 id in a hybrid request,
    /// one from before the id in a classical one, the only kind its holder reads.
    pub(crate) fn admission_in(&self, signatures: Signatures) -> Option<Admission> {
        let admission = self.admission.as_ref()?;
        (admission.pq_key_id.is_some() == (signatures == Signatures::Hybrid)).then(|| admission.clone())
    }
}

impl Admission {
    /// This admission as a holder reads it: with its ML-DSA-65 half when the holder's challenge says it reads one
    /// (`Challenge::admission_pq`), and without it for a holder from before it, which refuses the field.
    pub(crate) fn for_holder(self, reads_pq: bool) -> Self {
        if reads_pq { self } else { Self { pq: None, ..self } }
    }

    /// `key`, with the ML-DSA-65 key whose id is `pq_key_id`, of an enclave running `release`, admitted by
    /// `signer` for `domain`: by both halves of a signer with an ML-DSA-65 key.
    /// Error cases:
    /// - the signer cannot sign (see `AdminSigner::sign_typed`)
    pub(crate) async fn sign_with(
        signer: &AdminSigner,
        domain: CheckpointDomain,
        (key, pq_key_id): (AccountId, [u8; 32]),
        release: [u8; 32],
    ) -> anyhow::Result<Self> {
        let (pq_key_id, release) = (Some(B256::from(pq_key_id)), B256::from(release));
        let (separator, struct_hash) = typed_hashes(domain, key, pq_key_id, release);
        let signed = signer.sign_typed(separator, struct_hash).await?;
        Ok(Self { key, pq_key_id, release, signature: signed.ecdsa, pq: signed.pq })
    }

    /// `key`, with the ML-DSA-65 key whose id is `pq_key_id`, of an enclave running `release`, admitted for `domain`
    /// by `signer` and the ML-DSA-65 key whose seed is its scalar, as the tests' operators sign.
    #[cfg(test)]
    pub(crate) fn sign(
        signer: &k256::ecdsa::SigningKey,
        domain: CheckpointDomain,
        (key, pq_key_id): (AccountId, [u8; 32]),
        release: [u8; 32],
    ) -> Self {
        let (pq_key_id, release) = (Some(B256::from(pq_key_id)), B256::from(release));
        let digest = digest(domain, key, pq_key_id, release);
        let pq = crate::admin::PqKey::twin(signer).sign(digest).expect("AWS-LC signs");
        Self { key, pq_key_id, release, signature: eip712::sign(signer, &digest), pq: Some(pq) }
    }

    /// `key` of an enclave running `release`, admitted by `signer` for `domain` from before the ML-DSA-65 id, as an
    /// earlier `engine admin sign-admission` writes it: for tests of the one upgrade into hybrid signatures.
    #[cfg(test)]
    pub(crate) fn sign_classical(
        signer: &k256::ecdsa::SigningKey,
        domain: CheckpointDomain,
        key: AccountId,
        release: [u8; 32],
    ) -> Self {
        let release = B256::from(release);
        let signature = eip712::sign(signer, &digest(domain, key, None, release));
        Self { key, pq_key_id: None, release, signature, pq: None }
    }

    /// The key that signed it for `domain`; `None` for a signature that does not recover.
    pub(crate) fn signer(&self, domain: CheckpointDomain) -> Option<AccountId> {
        eip712::recover(&digest(domain, self.key, self.pq_key_id, self.release), &self.signature)
    }

    /// Checks it is signed for `domain` by `address` and, when `pq_key_id` names its ML-DSA-65 key, by that key
    /// over the same digest too, which an admission signed with ECDSA alone does not carry.
    /// Error cases:
    /// - the ECDSA signature is not `address`'s
    /// - `pq_key_id` names a key and the admission carries no ML-DSA-65 half, or not one by that key
    pub(crate) fn check_signed_by(
        &self,
        domain: CheckpointDomain,
        (address, pq_key_id): (AccountId, Option<B256>),
    ) -> anyhow::Result<()> {
        let signer = self.signer(domain);
        ensure!(signer == Some(address), "the admission is signed by {signer:?}, not by key {address}");
        let Some(id) = pq_key_id else { return Ok(()) };
        let pq = self.pq.as_ref().with_context(|| {
            format!("the admission carries no ML-DSA-65 signature, which key {address} signs with key {id}")
        })?;
        let digest = digest(domain, self.key, self.pq_key_id, self.release);
        ensure!(pq.verifies(id, digest), "the admission's ML-DSA-65 signature is not key {address}'s key {id}'s");
        Ok(())
    }

    /// Whether it names `key`, with the ML-DSA-65 key whose id is `pq_key_id`, running `release`.
    pub(crate) fn names(&self, (key, pq_key_id): (AccountId, [u8; 32]), release: [u8; 32]) -> bool {
        self.key == key && self.pq_key_id == Some(B256::from(pq_key_id)) && self.release == B256::from(release)
    }

    /// The admission in `dir`'s `ADMISSION_FILE`, if there is one.
    /// Error cases:
    /// - the file cannot be read, or does not parse
    pub(crate) fn read(dir: &Path) -> anyhow::Result<Option<Self>> {
        let path = dir.join(ADMISSION_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("{} does not parse", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }
}

impl Requester {
    /// `key`, with the admission in `dir` when it names `key` for `key`'s release, and, naming an ML-DSA-65 id,
    /// `key`'s; one naming another key, ML-DSA-65 key or release, or a file that does not read, is passed over,
    /// logged.
    pub(crate) fn with_admission(key: Arc<StandbyKeys>, dir: &Path) -> Self {
        let (address, release) = (key.address(), key.release().id());
        let pq_key_id = B256::from(key.pq_public_key().key_id());
        let admission = match Admission::read(dir) {
            Ok(Some(admission))
                if admission.key == address
                    && admission.release == B256::from(release)
                    && admission.pq_key_id.is_none_or(|named| named == pq_key_id) =>
            {
                Some(admission)
            }
            Ok(Some(admission)) => {
                warn!(
                    key = %address,
                    "the handover admission in {} names key {} (ML-DSA-65 key {:?}) for release {}, not this enclave's: \
                     it is not sent",
                    dir.display(),
                    admission.key,
                    admission.pq_key_id,
                    admission.release
                );
                None
            }
            Ok(None) => None,
            Err(e) => {
                warn!(key = %address, "the handover admission is not sent: {e:#}");
                None
            }
        };
        info!(
            key = %address,
            pq_key_id = %pq_key_id,
            release = %hex::encode(release),
            admitted = admission.is_some(),
            admission_names_pq_key = admission.as_ref().is_some_and(|admission| admission.pq_key_id.is_some()),
            "this enclave signs its handover requests with its standby key"
        );
        Self { key, admission }
    }
}

/// The predecessor's refusal to send its `what` for `reason`, which names, for a request in `signatures` that
/// carried no admission of the form its holder reads, the key this enclave signed it with and how an operator
/// admits that key.
pub(super) fn refused(
    cfg: &NodeConfig,
    (what, reason): (&str, &str),
    requester: Option<&Requester>,
    signatures: Signatures,
) -> anyhow::Error {
    let unadmitted = requester.filter(|requester| requester.admission_in(signatures).is_none());
    let Some(requester) = unadmitted else { return anyhow::anyhow!("the predecessor keeps its {what}: {reason}") };
    let dir = cfg.tee.sealing.as_ref().map(|sealing| sealing.dir.join(ADMISSION_FILE));
    let dir = dir.map_or_else(|| "the sealing directory".into(), |dir| dir.display().to_string());
    let (key, release) = (requester.key.address(), hex::encode(requester.key.release().id()));
    let pq_key_id = hex::encode(requester.key.pq_public_key().key_id());
    let admits = match signatures {
        Signatures::Hybrid => format!(
            "the key that answers for this release signs an admission naming both, `engine admin sign-admission` \
             with `--pq-key-id 0x{pq_key_id}`, into {dir}"
        ),
        Signatures::Classical => format!(
            "the predecessor's release reads only an admission from before hybrid member messages, naming the key \
             alone, which the key that answers for this release signs with that release's `engine admin \
             sign-admission`, into {dir}"
        ),
    };
    anyhow::anyhow!(
        "the predecessor keeps its {what}: {reason}. This enclave signed with its standby key {key} (ML-DSA-65 key \
         0x{pq_key_id}) for release 0x{release}: {admits}, or, for a turn's member, the candidate registers it as its \
         standby key"
    )
}

/// The EIP-712 digest an admission of `key`, with the ML-DSA-65 key whose id is `pq_key_id`, running `release`
/// signs, for `domain`; from before the id, for none.
fn digest(domain: CheckpointDomain, key: AccountId, pq_key_id: Option<B256>, release: B256) -> B256 {
    let (separator, struct_hash) = typed_hashes(domain, key, pq_key_id, release);
    typed_digest(separator, struct_hash)
}

/// The two hashes of the typed data `digest` combines, as a Ledger signs it: the deployment's domain separator, and
/// the struct hash of the admission, from before the ML-DSA-65 id when `pq_key_id` is `None`.
fn typed_hashes(domain: CheckpointDomain, key: AccountId, pq_key_id: Option<B256>, release: B256) -> (B256, B256) {
    let separator = eip712::domain(domain.chain_id, domain.vault).separator();
    let key = Address::from(key.0);
    let struct_hash = match pq_key_id {
        Some(pq_key_id) => HandoverAdmission { key, pqKeyId: pq_key_id, release }.eip712_hash_struct(),
        None => classical::HandoverAdmission { key, release }.eip712_hash_struct(),
    };
    (separator, struct_hash)
}

#[cfg(test)]
mod tests;
