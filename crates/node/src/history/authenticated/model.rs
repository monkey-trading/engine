//! This module defines the values the authenticated index stores and the keys it stores them under.
//!
//! The index stores lists of each account's events. The account's all-kind list holds the account's events of every
//! kind. The account also has a list for each kind of event that it has, which holds the account's events of that
//! kind. Each event therefore sits in two lists.
//!
//! A list is dense, which means its events sit at consecutive ranks from `lo` up to, but not including, `hi`, with no
//! gap. Each rank stores a header (`Row`) that locates one event, not the event itself.
//!
//! A list generation is a number that the index allocates from `State::next_generation` each time it creates a
//! list. Rank keys include the generation, which is unique across the tree. A list that empties and is created
//! again therefore never reuses the keys of its earlier ranks.
//!
//! The expiry queue holds one item (`Queued`) for every event, in the order the index added them. Expiry removes
//! events from the front of the queue.
//!
//! An event's payload is its JSON, stored in chunks of `PAYLOAD_CHUNK_BYTES`. A chunk's key includes the account,
//! the kind, the event's cursor and the chunk's ordinal, so no two events share a chunk.
//!
//! A header is stored as its fields in order, each of a fixed width and big-endian (`Stored`). Each header is a
//! few dozen bytes.
//!
//! This module does not read or write the tree. `lists`, `blobs` and `ingest` read and write these values, and
//! `page` reads them.

use anyhow::{Context, Result, bail, ensure};
use engine_core::event::Event;
use engine_core::types::{AccountId, Millis};

use crate::authenticated::Fields;
use crate::history::authenticated::state::State;
use crate::history::{HistoryEvent, KINDS};
use crate::log::Offset;

pub(super) const PAYLOAD_CHUNK_BYTES: usize = crate::authenticated::CHUNK_BYTES;

/// A value the index stores under a key. The value encodes to bytes, and decodes back from exactly those bytes.
pub(super) trait Stored: Sized {
    /// Returns the value's stored bytes.
    fn encode(&self) -> Vec<u8>;

    /// Returns the value whose stored bytes are `bytes`.
    /// Error cases:
    /// - the bytes are not exactly one value's encoding
    fn decode(bytes: &[u8]) -> Result<Self>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ListId {
    pub account: AccountId,
    pub kind: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Metadata {
    pub generation: u64,
    pub lo: u64,
    pub hi: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Position {
    pub generation: u64,
    pub rank: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Payload {
    pub length: u64,
    pub chunks: u64,
}

/// The header of one event. It is stored at the event's rank in the account's list of every kind, and in the
/// account's list of the event's kind. A list stores headers, never serialized events, whose size has no limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub account: AccountId,
    pub kind: u8,
    pub cursor: Offset,
    pub ts: Millis,
    pub payload: Payload,
}

/// One item of the expiry queue: the queued event's account and kind, and its position in each of its two lists.
/// Expiry reads the event's header from the lists at those positions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Queued {
    pub account: AccountId,
    pub kind: u8,
    pub all: Position,
    pub by_kind: Position,
}

impl Stored for Metadata {
    /// Returns the bytes of the list's generation, `lo` and `hi`, in that order.
    fn encode(&self) -> Vec<u8> {
        [self.generation, self.lo, self.hi].iter().flat_map(|field| field.to_be_bytes()).collect()
    }

    /// Returns the list metadata that `bytes` encode.
    /// Error cases:
    /// - the bytes are not exactly three counters
    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut fields = Fields::new(bytes);
        let metadata = Self { generation: fields.u64()?, lo: fields.u64()?, hi: fields.u64()? };
        fields.end()?;
        Ok(metadata)
    }
}

impl Stored for Row {
    /// Returns the bytes of the header's account, kind, cursor seq, cursor index, timestamp, payload length and
    /// chunk count, in that order.
    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(57);
        bytes.extend_from_slice(&self.account.0);
        bytes.push(self.kind);
        bytes.extend_from_slice(&self.cursor.seq.to_be_bytes());
        bytes.extend_from_slice(&self.cursor.index.to_be_bytes());
        bytes.extend_from_slice(&self.ts.to_be_bytes());
        bytes.extend_from_slice(&self.payload.length.to_be_bytes());
        bytes.extend_from_slice(&self.payload.chunks.to_be_bytes());
        bytes
    }

    /// Returns the header that `bytes` encode.
    /// Error cases:
    /// - the bytes are not exactly one header's fields
    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut fields = Fields::new(bytes);
        let row = Self {
            account: AccountId(fields.take()?),
            kind: fields.byte()?,
            cursor: Offset { seq: fields.u64()?, index: u32::from_be_bytes(fields.take()?) },
            ts: i64::from_be_bytes(fields.take()?),
            payload: Payload { length: fields.u64()?, chunks: fields.u64()? },
        };
        fields.end()?;
        Ok(row)
    }
}

impl Stored for Queued {
    /// Returns the bytes of the item's account and kind, then its generation and rank in the all-kind list, then
    /// its generation and rank in the list of its kind.
    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(53);
        bytes.extend_from_slice(&self.account.0);
        bytes.push(self.kind);
        for position in [self.all, self.by_kind] {
            bytes.extend_from_slice(&position.generation.to_be_bytes());
            bytes.extend_from_slice(&position.rank.to_be_bytes());
        }
        bytes
    }

    /// Returns the queue item that `bytes` encode.
    /// Error cases:
    /// - the bytes are not exactly one queue item's fields
    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut fields = Fields::new(bytes);
        let queued = Self {
            account: AccountId(fields.take()?),
            kind: fields.byte()?,
            all: Position { generation: fields.u64()?, rank: fields.u64()? },
            by_kind: Position { generation: fields.u64()?, rank: fields.u64()? },
        };
        fields.end()?;
        Ok(queued)
    }
}

impl ListId {
    /// Returns the key of the list's metadata. The key separates the account's all-kind list from its list of each
    /// kind.
    pub fn key(self) -> Vec<u8> {
        let mut key = b"history/v2/meta/".to_vec();
        key.extend_from_slice(&self.account.0);
        match self.kind {
            None => key.push(0),
            Some(kind) => key.extend_from_slice(&[1, kind]),
        }
        key
    }
}

impl Metadata {
    /// Checks that the list holds at least one rank and that its generation has been allocated.
    /// Error cases:
    /// - `lo` is not below `hi`
    /// - the generation is not below `State::next_generation`
    pub fn validate(&self, state: &State) -> Result<()> {
        ensure!(self.lo < self.hi, "empty or reversed history list");
        ensure!(self.generation < state.next_generation, "unallocated history list generation");
        Ok(())
    }

    /// Returns the position of `rank` in this list's generation, which is unique across the tree.
    pub fn position(&self, rank: u64) -> Position {
        Position { generation: self.generation, rank }
    }
}

impl Position {
    /// Returns the key of the fixed-size header stored at this position.
    pub fn key(self) -> Vec<u8> {
        let mut key = b"history/v2/rank/".to_vec();
        key.extend_from_slice(&self.generation.to_be_bytes());
        key.extend_from_slice(&self.rank.to_be_bytes());
        key
    }
}

impl Payload {
    /// Checks that the chunk count is the one the authenticated length gives, which is the length divided by
    /// `PAYLOAD_CHUNK_BYTES` and rounded up.
    /// Error cases:
    /// - the length is zero
    /// - the chunk count differs
    pub fn validate(self) -> Result<()> {
        let size = PAYLOAD_CHUNK_BYTES as u64;
        let expected = self.length / size + u64::from(!self.length.is_multiple_of(size));
        ensure!(self.length != 0 && self.chunks == expected, "invalid history payload descriptor");
        Ok(())
    }

    /// Returns the length that chunk `ordinal` must have. Every chunk is `PAYLOAD_CHUNK_BYTES` long except the last,
    /// which holds the rest. The arithmetic is checked and never wraps.
    /// Error cases:
    /// - the payload is invalid
    /// - `ordinal` is not below the chunk count
    /// - the arithmetic overflows
    /// - the length does not fit a `usize`
    pub fn chunk_len(self, ordinal: u64) -> Result<usize> {
        self.validate()?;
        ensure!(ordinal < self.chunks, "history payload chunk outside descriptor");
        let offset = ordinal.checked_mul(PAYLOAD_CHUNK_BYTES as u64).context("payload offset overflow")?;
        let remaining = self.length.checked_sub(offset).context("payload offset exceeds length")?;
        usize::try_from(remaining.min(PAYLOAD_CHUNK_BYTES as u64)).context("payload chunk length")
    }
}

impl Queued {
    /// Returns the identity of the account's all-kind list.
    pub fn all_list(&self) -> ListId {
        ListId { account: self.account, kind: None }
    }

    /// Returns the identity of the account's list of this item's kind.
    pub fn kind_list(&self) -> ListId {
        ListId { account: self.account, kind: Some(self.kind) }
    }
}

impl Row {
    /// Checks that the header belongs to `list`, lies within the indexed commands and the retention, and has a
    /// valid payload.
    /// Error cases:
    /// - the account differs from the list's
    /// - the kind is unknown
    /// - the kind differs from the list's kind for a list of one kind
    /// - the state records no indexed command
    /// - the cursor's seq or the timestamp is past the last indexed command
    /// - the timestamp is negative
    /// - the timestamp is older than the horizon
    /// - the payload is invalid
    pub fn validate(&self, list: ListId, state: &State) -> Result<()> {
        ensure!(self.account == list.account, "history account mismatch");
        ensure!(usize::from(self.kind) < KINDS.len(), "unknown history event kind");
        ensure!(list.kind.is_none_or(|kind| kind == self.kind), "history list kind mismatch");
        let last = state.last_command.context("history row without command progress")?;
        ensure!(self.cursor.seq <= last.seq, "history cursor beyond command progress");
        ensure!(self.ts >= 0 && self.ts <= last.ts, "history event time beyond command progress");
        ensure!(self.ts >= state.horizon(), "expired history event remains in a list");
        self.payload.validate()
    }

    /// Returns the identity of the account's all-kind list.
    pub fn all_list(&self) -> ListId {
        ListId { account: self.account, kind: None }
    }

    /// Returns the identity of the account's list of this event's kind.
    pub fn kind_list(&self) -> ListId {
        ListId { account: self.account, kind: Some(self.kind) }
    }

    /// Returns the key of the payload chunk `ordinal`. The key includes the account, the kind, the event's cursor
    /// and the ordinal, and the `Store` adds the namespace.
    pub fn chunk_key(&self, ordinal: u64) -> Vec<u8> {
        let mut key = b"history/v2/payload/".to_vec();
        key.extend_from_slice(&self.account.0);
        key.push(self.kind);
        key.extend_from_slice(&self.cursor.seq.to_be_bytes());
        key.extend_from_slice(&self.cursor.index.to_be_bytes());
        key.extend_from_slice(&ordinal.to_be_bytes());
        key
    }

    /// Returns the event in the API's shape. The caller passes `event` only after verifying the complete payload.
    pub fn into_event(self, event: Event) -> HistoryEvent {
        HistoryEvent { cursor: self.cursor, ts: self.ts, event }
    }
}

/// Returns the storage tag of `kind`, which is the kind's position in `KINDS`.
/// Error cases:
/// - the kind is not in `KINDS`
/// - the kind's position does not fit a byte
pub(super) fn kind_id(kind: &str) -> Result<u8> {
    let index = KINDS.iter().position(|known| *known == kind).context("unknown history kind")?;
    u8::try_from(index).context("history kind tag overflow")
}

/// Returns the storage tag of `event`'s kind. The match reads only the event's variant, so no JSON value of the
/// event, whose size has no limit, is built.
/// Error cases:
/// - the event is not an account-history kind
/// - the event's kind is missing from `KINDS`
pub(super) fn event_kind(event: &Event) -> Result<u8> {
    let kind = match event {
        Event::Deposited { .. } => "deposited",
        Event::DepositRejected { .. } => "deposit_rejected",
        Event::WithdrawalApproved { .. } => "withdrawal_approved",
        Event::WithdrawalRejected { .. } => "withdrawal_rejected",
        Event::OrderAccepted { .. } => "order_accepted",
        Event::OrderRejected { .. } => "order_rejected",
        Event::MultiOrderAccepted { .. } => "multi_order_accepted",
        Event::MultiOrderRejected { .. } => "multi_order_rejected",
        Event::OrderCancelled { .. } => "order_cancelled",
        Event::Fill(_) => "fill",
        Event::CloseOut { .. } => "close_out",
        Event::BadDebt { .. } => "bad_debt",
        Event::WriteOffRepaid { .. } => "write_off_repaid",
        Event::Financing { .. } => "financing",
        Event::EmissionAllocated { .. } => "emission_allocated",
        Event::CustodyDepositChanged { .. } => "custody_deposit_changed",
        Event::CustodyDepositRejected { .. } => "custody_deposit_rejected",
        Event::WithdrawalQueued { .. } => "withdrawal_queued",
        Event::WithdrawalQueueUpdated { .. } => "withdrawal_queue_updated",
        Event::CorporateDividend { .. } => "corporate_dividend",
        Event::CorporateCashInLieu { .. } => "corporate_cash_in_lieu",
        Event::Staked { .. } => "staked",
        Event::Unstaked { .. } => "unstaked",
        Event::Slashed { .. } => "slashed",
        Event::StakingRejected { .. } => "staking_rejected",
        Event::DistributionAllocated { .. } => "distribution_allocated",
        Event::OperatorShareAllocated { .. } => "operator_share_allocated",
        Event::OperatorShareWithheld { .. } => "operator_share_withheld",
        Event::EligibilityAttested { .. } => "eligibility_attested",
        Event::EligibilityRejected { .. } => "eligibility_rejected",
        Event::DepositPending { .. } => "deposit_pending",
        Event::DepositHeld { .. } => "deposit_held",
        Event::SessionKeyRegistered { .. } => "session_key_registered",
        Event::SessionKeyRevoked { .. } => "session_key_revoked",
        Event::SessionKeyRejected { .. } => "session_key_rejected",
        Event::PositionLevelsSet { .. } => "position_levels_set",
        Event::PositionLevelTriggered { .. } => "position_level_triggered",
        Event::GuaranteedStopFilled(_) => "guaranteed_stop_filled",
        Event::BinaryFilled(_) => "binary_filled",
        Event::BinaryPayout(_) => "binary_payout",
        Event::PositionLevelsRemoved { .. } => "position_levels_removed",
        Event::AwardApproved(_) => "award_approved",
        Event::AwardPaid(_) => "award_paid",
        Event::SubAccountOpened(_) => "sub_account_opened",
        Event::SubAccountRejected(_) => "sub_account_rejected",
        Event::FundsTransferred(_) => "funds_transferred",
        Event::FundsReceived(_) => "funds_received",
        Event::TransferRejected(_) => "transfer_rejected",
        Event::NotesSubscribed(_) => "notes_subscribed",
        Event::NotesRedemptionQueued(_) => "notes_redemption_queued",
        Event::NotesRedeemed(_) => "notes_redeemed",
        Event::NotesRejected { .. } => "notes_rejected",
        Event::RequestRefused { .. } => "request_refused",
        Event::ReissueQueued { .. } => "reissue_queued",
        Event::ReissueRefused { .. } => "reissue_refused",
        // These variants are listed rather than matched by a wildcard. A new event therefore does not compile
        // until it is classified.
        Event::HouseCapitalMoved { .. }
        | Event::BinaryListed(_)
        | Event::BinarySettled(_)
        | Event::CorporateActionScheduled { .. }
        | Event::CorporateEntitlementsCaptured { .. }
        | Event::CorporateSplit { .. }
        | Event::CorporateActionApplied { .. }
        | Event::CorporateActionFailed { .. }
        | Event::FinancingApplied { .. }
        | Event::BenchmarkRateMissing { .. }
        | Event::BenchmarkRateObserved { .. }
        | Event::BenchmarkRateUndated { .. }
        | Event::MarketOpened { .. }
        | Event::MarketClosed { .. }
        | Event::MarketPreOpen { .. }
        | Event::MarketReopened { .. }
        | Event::MarketRolled { .. }
        | Event::StressChanged { .. }
        | Event::HouseLossChanged { .. }
        | Event::PricesRejected { .. }
        | Event::AdminApplied
        | Event::AdminRejected { .. }
        | Event::InputRefused { .. }
        | Event::TraceHorizonRefused { .. }
        | Event::MirroredInputRefused { .. }
        | Event::EmissionPeriodClosed { .. }
        | Event::EmissionPeriodsCancelled { .. }
        | Event::DistributionEpochClosed { .. }
        | Event::DistributionEpochsSkipped { .. }
        | Event::RotationSwitched { .. }
        | Event::OperatorElected { .. }
        | Event::OperatorInstalled { .. }
        | Event::ElectionRejected { .. }
        | Event::ElectionRefused { .. }
        | Event::InstallationRefused { .. }
        | Event::RotationSetAdopted { .. }
        | Event::TurnAssigned { .. }
        | Event::TurnRefused { .. }
        | Event::TurnTaken { .. }
        | Event::TurnTakenRejected { .. }
        | Event::RolledBack(_)
        | Event::RollbackRefused { .. }
        | Event::ProposalScheduled { .. }
        | Event::RestrictionApplied { .. }
        | Event::ProposalRefused { .. }
        | Event::RestrictionLapsed { .. }
        | Event::OperatorFaultProven { .. }
        | Event::OperatorFaultRefused { .. }
        | Event::StateCarried(_)
        | Event::NotesAccrued(_)
        | Event::NoteTermsSet(_)
        | Event::CatchUpDeferred { .. } => bail!("event is not an account-history kind"),
    };
    kind_id(kind)
}

/// Returns the key of the expiry queue's item at `ordinal`. The key lies outside the `Store`'s reserved internal
/// prefix.
pub(super) fn queue_key(ordinal: u64) -> Vec<u8> {
    let mut key = b"history/v2/queue/".to_vec();
    key.extend_from_slice(&ordinal.to_be_bytes());
    key
}
