//! The handover's wire messages: the predecessor's challenge, the successor's request, the
//! predecessor's answers, and the successor's confirmation.

use serde::{Deserialize, Serialize};

use super::Evidence;
use super::tail;

/// The predecessor's first message on each connection, which the successor's request binds, so a
/// request or confirmation recorded on one connection is refused on any other.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Challenge {
    /// 32 random bytes, hex.
    pub(super) nonce: String,
    /// Whether the holder takes a request only from the successor's own enclave: signed by its standby
    /// key (`member_digest`), with the admission naming that key where it has one. A holder from before
    /// that check sends none, and refuses a request with either field, so a successor sends it neither.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) standby: bool,
    /// The KEM the holder hands over under, `KEM_ID`, which the successor requires (`ensure_kem`). A holder from
    /// before X-Wing names none, and a successor from before it refuses a challenge that names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) kem: Option<u16>,
    /// The format of the key set the holder hands over, `KEY_SET_FORMAT`, whose keys carry an ML-DSA-65 seed and an
    /// X-Wing seed. A holder from before the encryption key states format 2, whose keys carry no X-Wing seed. A holder
    /// from before the hybrid identity names none, and a successor from before it refuses a challenge that names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) key_set: Option<u32>,
    /// The signatures the holder takes, `SIGNATURES`: hybrid (`signatures`). A holder from before them names none,
    /// and a successor from before them refuses a challenge that names them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) signatures: Option<u32>,
    /// Whether the holder may require an admission's ML-DSA-65 half (`Admission::pq`): named by a holder whose config
    /// names the operator's ML-DSA-65 key, whose log may record the key's id, or an operator registry, which names an
    /// ML-DSA-65 key id beside every admin key it names (`asks_admission_pq`). Such a holder requires the half under the
    /// registry's id for the registry's operator or a turn's member, and under the log's id for the log's operator. A
    /// holder from before it refuses an admission that carries the half, and one whose config names neither requires
    /// none: to either, a successor sends the ECDSA half alone. A successor from before it refuses a challenge that
    /// names it, so a holder names it only when it may need it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) admission_pq: bool,
}

impl Challenge {
    /// This release's challenge over `nonce`: asking for the standby key's signature, under X-Wing, for keys of
    /// `KEY_SET_FORMAT`, in hybrid signatures, and for an admission's ML-DSA-65 half when `admission_pq`, as a holder
    /// whose config names the operator's ML-DSA-65 key or an operator registry asks.
    pub(super) fn of_this_release(nonce: [u8; 32], admission_pq: bool) -> Self {
        Self {
            nonce: hex::encode(nonce),
            standby: true,
            kem: Some(super::KEM_ID),
            key_set: Some(super::KEY_SET_FORMAT),
            signatures: Some(super::SIGNATURES),
            admission_pq,
        }
    }
}

/// The successor's request: a one-time public key, the config it runs with and, for the keys, the
/// newest protocol version its build reads, and its quote over them and the connection's challenge,
/// which the successor also signs with its release's standby key, with the admission naming that key
/// where it has one.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    /// The X-Wing public key the keys are encrypted to, hex.
    pub(super) public_key: String,
    /// The KEM the key is for, `KEM_ID`, which the holder requires (`ensure_kem`): a successor from before X-Wing
    /// names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) kem: Option<u16>,
    /// The key-set format the successor reads, the challenge's, which a holder with the hybrid identity requires for
    /// the keys (`ensure_requested_key_set`); none to a holder from before it, which refuses the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) key_set: Option<u32>,
    /// The SHA-256 of the successor's config file, hex: with the quote's measurement, its release.
    pub(super) config_sha256: String,
    /// The last seq of the log copy the successor restored from the published archive, if any: the
    /// handover carries every segment past it, so nothing sequenced up to the stop is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) log_tip: Option<u64>,
    /// A following successor's tip, which asks for the entries past it alone (`tail_report_data`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) tail: Option<tail::Tip>,
    /// The newest protocol version the successor's build reads (`v51`), which every request for the
    /// keys names and its quote binds; a request for the secrets alone stops nothing and names none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) reads: String,
    /// Asks for the delivered secrets alone, with no stop: its quote binds that under its own tag.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) secrets_only: bool,
    /// The turn's assignment the successor read and takes, which its quote binds
    /// (`bound_report_data`) and the holder admits only while it reads the same (#596).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) binding: Option<super::assigned::Binding>,
    /// The signatures the request is signed in, the challenge's (`signatures`): none to a holder from before
    /// hybrid signatures, which refuses the field, and which a holder with them refuses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) signatures: Option<u32>,
    /// The successor's standby key's hybrid signature over the report data bound to the key (`member_digest`,
    /// `standby_report_data`), which a holder with hybrid signatures requires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) standby: Option<StandbySignature>,
    /// The standby key's ECDSA signature alone over the report data (`member_digest`), which only a request to a
    /// holder from before hybrid signatures carries, for the one upgrade into them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) standby_signature: Option<String>,
    /// The admission naming the standby key that signed, for a successor whose key the schedule does
    /// not list as promotable (`admission`): naming its ML-DSA-65 key's id in a hybrid request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) admission: Option<super::admission::Admission>,
    pub(super) evidence: Evidence,
}

/// A request's hybrid signature by the successor's standby key: the key, which the request's report data binds
/// with its ML-DSA-65 key's id (`standby_report_data`), and both halves over that report data (`member_digest`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StandbySignature {
    /// The standby key's address.
    pub(crate) key: engine_core::types::AccountId,
    /// Its ML-DSA-65 public key, standard base64.
    pub(crate) pq_public_key: String,
    /// The ECDSA half, `0x` hex.
    pub(crate) signature: String,
    /// The ML-DSA-65 half, standard base64.
    pub(crate) pq_signature: String,
}

/// The predecessor's answers.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Reply {
    /// The keys, encrypted to the request's public key, and the predecessor's quote over them. The
    /// keys name every log segment past the successor's tip (`handover_tails`), and each segment's
    /// bytes follow as one raw frame, so the listings are bound by the attested ciphertext.
    Keys { encapped_key: String, ciphertext: String, evidence: Evidence },
    /// Why the predecessor keeps the keys.
    Refused { reason: String },
    /// A tail request the predecessor would not serve, refused before its stop: it keeps the keys
    /// and sequences on.
    Missed { reason: String, miss: tail::TailMiss },
    /// The confirmation verified, signed with the handed-over key so the host cannot forge it: the
    /// predecessor exits. Hybrid, but from a holder from before hybrid signatures, whose acknowledgement carries
    /// ECDSA alone.
    Confirmed {
        signature: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pq_signature: Option<String>,
    },
    /// The delivered secrets, encrypted to the request's public key, and the predecessor's quote
    /// over them. Sequencing goes on.
    Secrets { encapped_key: String, ciphertext: String, evidence: Evidence },
}

/// The successor's proof that it holds the keys: the handed-over key's hybrid signature, the ECDSA half alone to
/// a holder from before hybrid signatures, which refuses the field.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Confirm {
    pub(super) signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pq_signature: Option<String>,
}
