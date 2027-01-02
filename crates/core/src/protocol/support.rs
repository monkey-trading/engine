//! What a rule set supports, for the code paths that ask of a version rather than compare it.

use crate::protocol::ProtocolVersion;

impl ProtocolVersion {
    /// The newest version this build implements.
    pub const LATEST: ProtocolVersion = ProtocolVersion::V128;

    /// The first version in which each market's pending listing notice has a leaf of its own
    /// (`merkle::Lodging::ListingNotice`).
    ///
    /// The rule's code and tests read this constant. These also name the version:
    /// - the version list and `LATEST`;
    /// - the reference session's part and its proposal id;
    /// - the reference logs `v127.jsonl` and `v127-vault.jsonl`;
    /// - the mass events benchmark's activations and its `LATEST` check;
    /// - the guest budget's inputs under the version before, `V126`;
    /// - `docs/security-model.md`.
    pub const NOTICE_LEAVES: ProtocolVersion = ProtocolVersion::V127;

    /// Whether access screening applies; the standalone legacy V25 rules predate access.
    pub fn supports_access(self) -> bool {
        self == Self::V24 || self >= Self::V26
    }

    /// Whether a client request's screening evidence must name the request it answers, as before `V85`;
    /// from `V85` it may name none and cover the account. A deposit's evidence always names its own.
    pub fn binds_screening_to_request(self) -> bool {
        self < Self::V85
    }

    /// Returns whether the engine rejects a custody reference of exactly eight bytes, which it does in protocol
    /// version `V124` and later (`bounds::input`).
    pub fn rejects_eight_byte_references(self) -> bool {
        self >= Self::V124
    }

    /// The protocol version of the deposit receipts rule (`deposits::receipts_required`). An activation that crosses it
    /// checks whether a recorded receipt backs each held and pending deposit of a log that records
    /// `RequireDepositReceipts`. On every log, the activation also checks whether the receipt recorded under a held or
    /// pending deposit's reference backs it. In this version and later, each root also writes the held and pending
    /// deposit leaves at a changed receipt's reference again (`Engine::deposit_leaf_references`). In this version and
    /// later, the engine also rejects a retry of a pending deposit under the reference of a recorded receipt that does
    /// not back it. This applies on every log.
    ///
    /// The rule's code, tests and messages read this constant and `BEFORE_DEPOSIT_RECEIPTS`. These also name the
    /// version:
    /// - the version list and `LATEST`;
    /// - the reference session's part and its proposal id;
    /// - the reference logs `v125.jsonl` and `v125-vault.jsonl`, and the late record's message in the node's
    ///   `v125.jsonl`;
    /// - `docs/security-model.md`.
    pub const DEPOSIT_RECEIPTS_FROM: ProtocolVersion = ProtocolVersion::V125;

    /// The protocol version one below `DEPOSIT_RECEIPTS_FROM`.
    pub const BEFORE_DEPOSIT_RECEIPTS: ProtocolVersion = ProtocolVersion::V124;

    /// Returns whether this version is `DEPOSIT_RECEIPTS_FROM` or a later one. In those versions, a log cannot start to
    /// record `RequireDepositReceipts` (`deposits::receipts_required`). Each root also writes the held and pending
    /// deposit leaves at a changed receipt's reference again. A retry of a pending deposit under the reference of a
    /// receipt that does not back it is rejected on every log.
    pub fn checks_deposit_receipts(self) -> bool {
        self >= Self::DEPOSIT_RECEIPTS_FROM
    }

    /// Whether this rule set credits exact receipts with withdrawal principal locks.
    pub fn supports_deposit_finality(self) -> bool {
        self >= ProtocolVersion::V20
    }

    /// Whether this is `V2`, which engine state leaves out of its encoding.
    pub fn is_v2(&self) -> bool {
        *self == ProtocolVersion::V2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_before_the_deposit_receipts_rule_is_the_one_just_below_it() {
        let (before, from) = (ProtocolVersion::BEFORE_DEPOSIT_RECEIPTS, ProtocolVersion::DEPOSIT_RECEIPTS_FROM);
        assert_eq!(before as u32 + 1, from as u32);
    }
}
