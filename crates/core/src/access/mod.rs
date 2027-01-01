//! Recorded access policy, signed client eligibility, and screening inputs for V24.
//!
//! A declaration always needs the account's signature, as every client request does under these rules
//! (`auth`), and signs its class's exact statement. Like an order or a withdrawal, it carries the
//! source's signed evidence for its account and peer, which the engine checks against the recorded
//! source and freshness bound on every replay. `config/access-source.md` gives the source's domain,
//! freshness and subject binding.

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::auth::RequestAuth;
use crate::eip712::{B256, Signature};
use crate::price::MAX_QUOTE_LEAD_MS;
use crate::types::{AccountId, Millis};

mod engine;
mod receipts;
pub use receipts::receipt_access_deposit;

/// How far ahead of the sequenced time source evidence may be stamped: the host clock that stamps
/// commands may lag the source's within trusted time's drift, as it may lag a venue's.
pub const MAX_EVIDENCE_LEAD_MS: Millis = MAX_QUOTE_LEAD_MS;

/// A client's declaration, without additional qualification claims.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum EligibilityClass {
    Professional,
    EligibleClient,
}

impl EligibilityClass {
    /// The complete statement shown to and signed by this client.
    pub fn statement(self) -> &'static str {
        match self {
            Self::Professional => "I attest that I am a professional client.",
            Self::EligibleClient => "I attest that I am an eligible client.",
        }
    }
}

/// A declaration always requires a signature, including in unsigned development logs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct EligibilityRequest {
    pub account: AccountId,
    pub class: EligibilityClass,
    pub auth: RequestAuth,
}

/// The source identity and freshness bound recorded once for the lifetime of a log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AccessPolicy {
    pub source: AccountId,
    pub max_age_ms: Millis,
}

/// The configured source classifies jurisdictions; the engine contains no country list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Jurisdiction {
    Allowed,
    UnitedStates,
    Sanctioned,
    Unknown,
}

/// Unknown screening results never mean clear.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SanctionsStatus {
    Clear,
    Sanctioned,
    Unknown,
}

/// Public screening inputs contain no IP address, endpoint, credential, or personal details.
///
/// `request_hash` binds the decision to one request: a deposit's, and a client request's before `V85`.
/// From `V85` a client request's decision may name none, so it covers its account and the client address
/// the source screened for as long as it is fresh.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Screening {
    pub source: AccountId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_hash: Option<B256>,
    pub observed_at: Millis,
    pub account: Option<AccountId>,
    pub payer: Option<AccountId>,
    pub jurisdiction: Jurisdiction,
    pub account_status: SanctionsStatus,
    pub payer_status: SanctionsStatus,
    pub signature: Signature,
}

/// A bounded source failure is logged as a typed reason, without transport error details.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SourceFailure {
    NotConfigured,
    MissingPeer,
    Unavailable,
    InvalidResponse,
    /// The node had no screening slot for the request. Nodes send it in protocol version `V126` and later
    /// (`request_limits`).
    Capacity,
}

/// The actual source result used for one action, including failures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum AccessEvidence {
    Screened(Screening),
    Failed { reason: SourceFailure },
}

/// A receipt access screening refused: held for good when the refusal holds deposits, otherwise
/// pending a retry. Its principal never entered cash or the withdrawal lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct UncreditedReceipt {
    /// The vault caller that funded the receipt, as the vault event names it.
    pub payer: Option<AccountId>,
    pub reason: AccessReject,
}

/// The funding address and source evidence a `V24` receipt credit is screened with.
#[derive(Clone, Copy, Default)]
pub(crate) struct CreditScreening<'a> {
    pub(crate) payer: Option<AccountId>,
    pub(crate) evidence: Option<&'a AccessEvidence>,
}

/// A final deposit screened at the custody boundary, including the actual funding address.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AccessDeposit {
    /// `None` credits house capital.
    pub account: Option<AccountId>,
    pub payer: Option<AccountId>,
    pub amount: Fixed,
    pub chain_ref: String,
}

/// No held deposit has an automatic release or refund path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct HeldDeposit {
    pub deposit: AccessDeposit,
    pub reason: AccessReject,
}

/// Deterministic access refusal reasons, carried in the public log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AccessReject {
    ProtocolInactive,
    PolicyMissing,
    EvidenceMissing,
    SourceNotConfigured,
    PeerUnknown,
    SourceUnavailable,
    SourceInvalid,
    EvidenceMismatch,
    EvidenceStale,
    UnitedStates,
    SanctionedJurisdiction,
    JurisdictionUnknown,
    AccountSanctioned,
    AccountUnknown,
    PayerSanctioned,
    PayerUnknown,
    /// The deposit names no funding address, as legacy vault events do, so it can never be screened.
    PayerMissing,
    EligibilityRequired,
    AlreadyAttested,
    DepositHeld,
    DepositPending,
    /// The node had no screening slot for the request, in protocol version `V126` and later.
    ScreeningCapacity,
}

impl Screening {
    /// The sanctions refusal this screening gives for the subjects an action checks: a confirmed
    /// sanction of either before an unknown status of either, so an unclassified subject never hides
    /// a sanctioned one.
    pub fn sanctions_refusal(&self, account: bool, payer: bool) -> Option<AccessReject> {
        let subjects = [
            (account, self.account_status, AccessReject::AccountSanctioned, AccessReject::AccountUnknown),
            (payer, self.payer_status, AccessReject::PayerSanctioned, AccessReject::PayerUnknown),
        ];
        let checked = || subjects.iter().filter(|(checked, ..)| *checked);
        checked()
            .find_map(|(_, status, sanctioned, _)| (*status == SanctionsStatus::Sanctioned).then_some(*sanctioned))
            .or_else(|| {
                checked().find_map(|(_, status, _, unknown)| (*status == SanctionsStatus::Unknown).then_some(*unknown))
            })
    }
}

impl AccessReject {
    /// Whether the refusal holds a deposit for good: a confirmed sanction of its account or payer, or
    /// no payer to screen. Every other refusal can be cured by a declaration, a classification, or a
    /// working source, so the deposit stays pending and is retried.
    pub fn holds_deposit(self) -> bool {
        matches!(self, Self::AccountSanctioned | Self::PayerSanctioned | Self::PayerMissing)
    }

    /// Whether the refusal had no verified source determination: the source failed, was absent, or
    /// gave evidence that did not verify.
    pub fn is_source_failure(self) -> bool {
        matches!(
            self,
            Self::PolicyMissing
                | Self::EvidenceMissing
                | Self::SourceNotConfigured
                | Self::PeerUnknown
                | Self::SourceUnavailable
                | Self::SourceInvalid
                | Self::EvidenceMismatch
                | Self::EvidenceStale
        )
    }
}
