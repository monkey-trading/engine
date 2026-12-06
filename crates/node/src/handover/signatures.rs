//! The handover's signatures across the release that makes them hybrid. From it on, a successor's standby key
//! signs its request on both halves, over report data that binds the key and its ML-DSA-65 key's id
//! (`standby_report_data`), which the request's quote binds too; an admission names that id
//! (`admission`); and the successor's confirmation and the holder's acknowledgement are hybrid, by the
//! handed-over key. A holder names `SIGNATURES` in its challenge, which a successor from before it cannot read,
//! so that successor stops before it sends a request, and a holder refuses every request that does not name
//! it, before its stop.
//!
//! The upgrade into hybrid signatures is the one exception, as the upgrade into X-Wing is: a successor asks a
//! holder whose challenge names no signatures once in that holder's format, the standby key's ECDSA half alone
//! with an admission from before the ML-DSA-65 id, and the confirmation and acknowledgement on ECDSA alone, and
//! raises the Warning `handover_classical_signatures`. The host carries the challenge and can strip the field.
//! That moves nothing: a holder with hybrid signatures refuses the classical request before its stop.

use anyhow::bail;
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;
use sha2::{Digest as _, Sha256};
use tracing::warn;

use crate::handover::admission::{Admission, Requester};
use crate::handover::messages::StandbySignature;
use crate::handover::{Request, padded};
use crate::log::CheckpointDomain;

/// The signatures every handover challenge and request of this release names: 2, hybrid. A release from before
/// them names none, and signs a request with its standby key's ECDSA half alone.
pub(crate) const SIGNATURES: u32 = 2;

/// The signatures a successor asks a holder in: hybrid, or, to a holder from before them, that release's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Signatures {
    Hybrid,
    Classical,
}

/// A request's report data as its quote binds it, with what signs it for `signatures`' holder.
pub(super) struct Signed {
    pub request: [u8; 64],
    pub standby: Option<StandbySignature>,
    pub standby_signature: Option<String>,
    pub admission: Option<Admission>,
}

impl Signatures {
    /// The signatures of the holder whose challenge names `named`: hybrid for `SIGNATURES`, the classical ones
    /// for none, as a holder from before them names none.
    /// Error cases:
    /// - `named` names other signatures
    pub(crate) fn of_holder(named: Option<u32>) -> anyhow::Result<Self> {
        match named {
            None => Ok(Self::Classical),
            Some(SIGNATURES) => Ok(Self::Hybrid),
            Some(other) => bail!(
                "the predecessor takes handover signatures in format {other}, and this release signs format {SIGNATURES}"
            ),
        }
    }

    /// The signatures a request names: `SIGNATURES` for hybrid ones, none for the classical ones, whose holder
    /// refuses a field it does not read.
    pub(crate) fn named(self) -> Option<u32> {
        match self {
            Self::Hybrid => Some(SIGNATURES),
            Self::Classical => None,
        }
    }

    /// `refusal` from a holder, saying for a classical request that its signatures came from a challenge naming
    /// none, which only a host's alteration explains if the holder signs hybrid.
    pub(crate) fn refused(self, refusal: anyhow::Error) -> anyhow::Error {
        match self {
            Self::Hybrid => refusal,
            Self::Classical => refusal.context(
                "this successor signed with ECDSA alone, as the holder's challenge named no signatures; if that holder \
                 signs hybrid, the host altered its challenge",
            ),
        }
    }

    /// Raises the Warning `handover_classical_signatures` once `what` came from a holder from before hybrid
    /// signatures; nothing for hybrid ones.
    pub(crate) fn warn_if_classical(self, what: &str) {
        if self == Self::Classical {
            warn!(
                alert = "handover_classical_signatures",
                what,
                "took the {what} from a holder from before hybrid member messages, once, for the upgrade into them: \
                 its request, confirmation and acknowledgement carried ECDSA alone"
            );
        }
    }
}

impl StandbySignature {
    /// The standby key's ML-DSA-65 key the request names.
    /// Error cases:
    /// - it is not 1,952 bytes of base64
    pub(crate) fn pq_key(&self) -> anyhow::Result<PqPublicKey> {
        PqPublicKey::from_base64(&self.pq_public_key)
            .map_err(|e| anyhow::anyhow!("the request's standby ML-DSA-65 key: {e}"))
    }
}

/// Refuses a successor's request that names other signatures than `SIGNATURES`, or none. A release from before
/// them cannot read this holder's challenge, which names them, so a request naming none comes from a connection
/// altered after it, or a successor signing for the one upgrade into them that this holder does not take.
/// Error cases:
/// - `named` is not `SIGNATURES`
pub(crate) fn ensure_requested_signatures(named: Option<u32>) -> anyhow::Result<()> {
    match named {
        Some(SIGNATURES) => Ok(()),
        None => bail!(
            "the successor's request names no signatures, so its standby key signed it with ECDSA alone: this holder \
             takes hybrid signatures alone (format {SIGNATURES}), and a release from before them cannot read this \
             holder's challenge, so the connection was altered after it"
        ),
        Some(other) => bail!("the successor signs format {other}, and this holder takes format {SIGNATURES}"),
    }
}

/// A request's report data bound to the requester's standby key `key` and its ML-DSA-65 key's id, under a tag of
/// its own, which the request's quote and its standby key's hybrid signature (`member_digest`) both bind: the
/// holder takes the ML-DSA key the quote its own enclave verified binds, never one the message alone names.
pub(crate) fn standby_report_data(
    domain: CheckpointDomain,
    report_data: &[u8; 64],
    key: AccountId,
    pq_key_id: &[u8; 32],
) -> [u8; 64] {
    let mut hash = Sha256::new();
    hash.update(b"engine.handover.standby.v1");
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault.0);
    hash.update(report_data);
    hash.update(key.0);
    hash.update(pq_key_id);
    padded(hash.finalize().into())
}

/// `report_data` as a holder binds it for `request`: to the standby key it names (`standby_report_data`), or as
/// it is for a request that names none, which the holder's admission refuses (`requester`).
/// Error cases:
/// - the request's standby ML-DSA-65 key is not 1,952 bytes of base64
pub(super) fn requested_report_data(
    domain: CheckpointDomain,
    report_data: &[u8; 64],
    request: &Request,
) -> anyhow::Result<[u8; 64]> {
    let Some(standby) = &request.standby else { return Ok(*report_data) };
    let pq = standby.pq_key()?;
    Ok(standby_report_data(domain, report_data, standby.key, &pq.key_id()))
}

/// `request`, the report data bound to `requester`'s standby key and signed on both halves for a holder with
/// hybrid signatures (`standby_report_data`), or signed on ECDSA alone, as it is, for one from
/// before them, each with the admission its holder reads; as it is, unsigned, with no `requester`.
/// Error cases:
/// - AWS-LC fails to sign
pub(super) fn signed(
    domain: CheckpointDomain,
    request: [u8; 64],
    requester: Option<&Requester>,
    signatures: Signatures,
) -> anyhow::Result<Signed> {
    let Some(requester) = requester else {
        return Ok(Signed { request, standby: None, standby_signature: None, admission: None });
    };
    let admission = requester.admission_in(signatures);
    Ok(match signatures {
        Signatures::Hybrid => {
            let (key, pq_key_id) = (requester.key.address(), requester.key.pq_public_key().key_id());
            let request = standby_report_data(domain, &request, key, &pq_key_id);
            let standby = Some(requester.sign_request(domain, &request)?);
            Signed { request, standby, standby_signature: None, admission }
        }
        Signatures::Classical => {
            let standby_signature = Some(requester.sign_classical(domain, &request).to_string());
            Signed { request, standby: None, standby_signature, admission }
        }
    })
}
