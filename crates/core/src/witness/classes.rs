//! Every kind of leaf the state tree holds, classed by how commands read it, which says what a step's witness must
//! give for it. The classes are the authority on what a step needs: the step checks each read a unit makes against the
//! classes of the kind it reads (`witness::reads`), the behaviour test fails on a read whose mode its kind's classes do
//! not allow, and a test fails on a kind of leaf with no class.

use std::fmt;

use crate::machine::ReadMode;

/// How commands read a kind of leaf.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    /// Given whole in every witness: the remaining state, the exit terms, or a set the witness holds every member of,
    /// against its committed size.
    Whole,
    /// Keyed by an address: derived from each address the lists name, closed over its family, given or proven absent.
    AccountKeyed,
    /// Keyed by a market id: the leaf of each market the unit reads, given, or proven absent at an id the remaining
    /// state does not name; a read of any other market the remaining state names ends the step.
    MarketKeyed,
    /// Looked up at a key the command names or derives, proven present or absent.
    PointLookup,
    /// Walked: each member a unit reads is one the lists name, the next after a walk's cursor being the least of the
    /// lists' keys after it, so one honest list fixes the walk.
    CountedWalk,
    /// A queue that runs without a gap from a committed head: read at its ends, by place, or whole.
    ContiguousQueue,
    /// Counted or tested for emptiness, by the size the remaining-state leaf commits (`merkle::SetCounts`).
    EmptinessByCount,
    /// Scanned whole: the receipts by the checks `V26`'s and `V77`'s activations make and the staking references by
    /// `V27`'s, run only by the activations that cross those versions, and members the lists name. From `V119` every
    /// custody command reads the receipts through the committed custody indexes instead (kinds 58 to 66).
    Scan,
    /// Read a group at a time: every member of the group a read names, given whole against the count the group's own
    /// leaf holds, as a corporate action's holders against the action's leaf.
    CountedGroup,
}

/// Each kind of leaf, by the kind byte its key starts with and the id it is keyed by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LeafKind {
    Globals,
    Account,
    Market,
    RequestNonce,
    CreditedRef,
    Markout,
    RestingOrder,
    Position,
    Entitlement,
    PeriodResult,
    Receipt,
    ReceiptIndex,
    LegacyPrincipal,
    Distribution,
    Staked,
    StakingRef,
    SessionKeys,
    CorporateAction,
    CorporateRef,
    EmissionLedger,
    ExitTerms,
    ToxicityScore,
    MarkoutSpread,
    OpenTime,
    VolumeBook,
    Levels,
    Eligibility,
    WithdrawalApproval,
    HeldDeposit,
    QueuedWithdrawal,
    PendingDeposit,
    UnfinalisedCredit,
    ReversedDeposits,
    Award,
    PendingRecord,
    HeldRecord,
    SubAccount,
    NoteHolding,
    NoteRedemption,
    BinaryHolding,
    Counts,
    WaitingElection,
    RotationSet,
    TurnAssignment,
    OperatorFault,
    PendingChange,
    TrailPeaks,
    RefusedTurn,
    OfficeServed,
    OfficeStint,
    FrozenModel,
    MarketBounds,
    ReversedDeposit,
    LaunchTerms,
    CustodyState,
    AboveFrontier,
    ReceiptsAtId,
    PendingReceipt,
    TerminalHold,
    MissingRun,
    UnheldPrincipal,
    LegacyCount,
    WithdrawalTicket,
    CorporateHolding,
    Lodged,
    RequestBuckets,
    RequestBudgets,
}

impl LeafKind {
    /// Every kind, in the order of their kind bytes.
    pub const ALL: [LeafKind; 67] = [
        LeafKind::Globals,
        LeafKind::Account,
        LeafKind::Market,
        LeafKind::RequestNonce,
        LeafKind::CreditedRef,
        LeafKind::Markout,
        LeafKind::RestingOrder,
        LeafKind::Position,
        LeafKind::Entitlement,
        LeafKind::PeriodResult,
        LeafKind::Receipt,
        LeafKind::ReceiptIndex,
        LeafKind::LegacyPrincipal,
        LeafKind::Distribution,
        LeafKind::Staked,
        LeafKind::StakingRef,
        LeafKind::SessionKeys,
        LeafKind::CorporateAction,
        LeafKind::CorporateRef,
        LeafKind::EmissionLedger,
        LeafKind::ExitTerms,
        LeafKind::ToxicityScore,
        LeafKind::MarkoutSpread,
        LeafKind::OpenTime,
        LeafKind::VolumeBook,
        LeafKind::Levels,
        LeafKind::Eligibility,
        LeafKind::WithdrawalApproval,
        LeafKind::HeldDeposit,
        LeafKind::QueuedWithdrawal,
        LeafKind::PendingDeposit,
        LeafKind::UnfinalisedCredit,
        LeafKind::ReversedDeposits,
        LeafKind::Award,
        LeafKind::PendingRecord,
        LeafKind::HeldRecord,
        LeafKind::SubAccount,
        LeafKind::NoteHolding,
        LeafKind::NoteRedemption,
        LeafKind::BinaryHolding,
        LeafKind::Counts,
        LeafKind::WaitingElection,
        LeafKind::RotationSet,
        LeafKind::TurnAssignment,
        LeafKind::OperatorFault,
        LeafKind::PendingChange,
        LeafKind::TrailPeaks,
        LeafKind::RefusedTurn,
        LeafKind::OfficeServed,
        LeafKind::OfficeStint,
        LeafKind::FrozenModel,
        LeafKind::MarketBounds,
        LeafKind::ReversedDeposit,
        LeafKind::LaunchTerms,
        LeafKind::CustodyState,
        LeafKind::AboveFrontier,
        LeafKind::ReceiptsAtId,
        LeafKind::PendingReceipt,
        LeafKind::TerminalHold,
        LeafKind::MissingRun,
        LeafKind::UnheldPrincipal,
        LeafKind::LegacyCount,
        LeafKind::WithdrawalTicket,
        LeafKind::CorporateHolding,
        LeafKind::Lodged,
        LeafKind::RequestBuckets,
        LeafKind::RequestBudgets,
    ];

    /// The byte the kind's keys start with. Two pairs share one, told apart by their ids' lengths: the eligibility
    /// declaration and the withdrawal approval (32), and the held deposit and the queued withdrawal (33). A queued
    /// withdrawal's id is eight bytes long. In protocol version `V124` and later, the engine rejects a custody
    /// reference of that length, so it records no new held deposit under one (`bounds::input`). A log from an earlier
    /// version may still hold such a deposit.
    pub fn byte(self) -> u8 {
        use LeafKind::*;
        match self {
            Globals => 0,
            Account => 1,
            Market => 2,
            RequestNonce => 3,
            CreditedRef => 4,
            Markout => 5,
            RestingOrder => 6,
            Position => 7,
            Entitlement => 8,
            PeriodResult => 9,
            Receipt => 10,
            ReceiptIndex => 11,
            LegacyPrincipal => 12,
            Distribution => 13,
            Staked => 14,
            StakingRef => 15,
            SessionKeys => 16,
            CorporateAction => 21,
            CorporateRef => 22,
            EmissionLedger => 23,
            ExitTerms => 24,
            ToxicityScore => 25,
            MarkoutSpread => 26,
            OpenTime => 27,
            VolumeBook => 28,
            Levels => 29,
            Eligibility | WithdrawalApproval => 32,
            HeldDeposit | QueuedWithdrawal => 33,
            PendingDeposit => 34,
            UnfinalisedCredit => 35,
            ReversedDeposits => 36,
            Award => 37,
            PendingRecord => 38,
            HeldRecord => 39,
            SubAccount => 40,
            NoteHolding => 41,
            NoteRedemption => 42,
            BinaryHolding => 43,
            Counts => 44,
            WaitingElection => 45,
            RotationSet => 46,
            TurnAssignment => 47,
            OperatorFault => 48,
            PendingChange => 49,
            TrailPeaks => 50,
            RefusedTurn => 51,
            OfficeServed => 52,
            OfficeStint => 53,
            FrozenModel => 54,
            MarketBounds => 55,
            ReversedDeposit => 56,
            LaunchTerms => 57,
            CustodyState => 58,
            AboveFrontier => 59,
            ReceiptsAtId => 60,
            PendingReceipt => 61,
            TerminalHold => 62,
            MissingRun => 63,
            UnheldPrincipal => 64,
            LegacyCount => 65,
            WithdrawalTicket => 66,
            CorporateHolding => 70,
            Lodged => 71,
            RequestBuckets => 75,
            RequestBudgets => 76,
        }
    }

    /// How commands read the kind. A kind read in several ways has each.
    pub fn classes(self) -> &'static [Class] {
        use Class::*;
        use LeafKind::*;
        match self {
            Globals | ExitTerms => &[Whole],
            // Every account by the activations that migrate one, a stake epoch's reserve and the catch-ups; whether
            // any is held by a carried genesis and opening the notes.
            Account => &[AccountKeyed, CountedWalk, EmptinessByCount],
            Market | MarkoutSpread => &[MarketKeyed],
            // An account's, or a session key's own sequence.
            RequestNonce => &[AccountKeyed, PointLookup],
            // Whether any is credited, for the unsigned operator commands and a carried genesis; the legacy ones by
            // the custody finality activation.
            CreditedRef | Receipt | StakingRef => &[PointLookup, EmptinessByCount, Scan],
            LegacyPrincipal => &[PointLookup, EmptinessByCount, Scan],
            // From `markout_base` without a gap, and an account's by its count.
            Markout => &[ContiguousQueue, AccountKeyed],
            // An account's by its count; a market's by the resting index rebuilt from the accounts listed.
            RestingOrder | Position | BinaryHolding => &[AccountKeyed, CountedWalk],
            Entitlement | PeriodResult | Staked => &[AccountKeyed, CountedWalk, EmptinessByCount],
            Distribution => &[AccountKeyed, EmptinessByCount],
            SessionKeys | SubAccount | NoteHolding => &[AccountKeyed, CountedWalk],
            CorporateAction => &[Whole],
            ReceiptIndex | CorporateRef | WithdrawalApproval | UnfinalisedCredit | PendingRecord | HeldRecord => {
                &[PointLookup]
            }
            EmissionLedger | ToxicityScore | OpenTime | VolumeBook | Levels | Eligibility | Counts => &[AccountKeyed],
            // An account's, which `V114`'s activation walks to move each into a leaf of its own.
            ReversedDeposits => &[AccountKeyed, CountedWalk],
            // Pending and held deposits by reference, walked by the exit terms' totals and `V91`'s records, counted by
            // a carried genesis.
            HeldDeposit | PendingDeposit => &[PointLookup, CountedWalk, EmptinessByCount],
            // By request seq, the next to approve at the queue's head.
            QueuedWithdrawal => &[PointLookup, CountedWalk],
            // By id from 0, each approval scanning them for its advisory and each close for those owed.
            Award | NoteRedemption => &[ContiguousQueue],
            // A market's, read only when it prices, a trail is set or a split scales them.
            TrailPeaks => &[PointLookup],
            // From `V114`, the collections that left the remaining state for leaves of their own, each given whole
            // against the number of their entries the remaining state commits (`merkle::SetCounts::relaid`).
            WaitingElection | RotationSet | TurnAssignment | OperatorFault | PendingChange | RefusedTurn
            | OfficeServed | OfficeStint | FrozenModel | MarketBounds | LaunchTerms => &[Whole],
            // An account's, complete against the count its reversed-deposit leaf holds.
            ReversedDeposit => &[AccountKeyed],
            // From `V119`, the committed custody indexes (`custody_indexes`). The custody state, which every root
            // writes, is given whole.
            CustodyState => &[Whole],
            // By reference or id, and walked: a frontier advance takes the live receipts from the lowest block, the
            // exit terms seek the missing runs and principals from the base and the highest live id, and a build or a
            // reorganisation seeks the run before an id.
            AboveFrontier | ReceiptsAtId | PendingReceipt | MissingRun | UnheldPrincipal => &[PointLookup, CountedWalk],
            // A transaction's terminal hold and its legacy credits' count, by its reference or hash.
            TerminalHold | LegacyCount => &[PointLookup],
            // By ticket, from the committed head without a gap.
            WithdrawalTicket => &[ContiguousQueue],
            // From `V118`, a corporate action's holders, each written by key at its capture and removed with it, and
            // walked one a unit by a payment and the action's removal; a read of an action's holders as a group, which
            // no step now makes, is given whole against the count the action's leaf holds.
            CorporateHolding => &[PointLookup, CountedWalk, CountedGroup],
            // In protocol version `V123` and later, the largest parts of the remaining state have leaves of their own,
            // and a step reads each part by its name. The witness gives each part that a unit reads, proven against its
            // leaf. A read of a part that the witness leaves out ends the step (`merkle::lodged`).
            Lodged => &[PointLookup],
            // These are an account's request buckets, and the budgets that every account shares, in protocol version
            // `V126` and later (`request_limits`). Every root writes the budgets, and the witness gives them whole.
            RequestBuckets => &[AccountKeyed],
            RequestBudgets => &[Whole],
        }
    }

    /// The read modes the kind's classes allow.
    pub fn modes(self) -> Vec<ReadMode> {
        let mut modes: Vec<ReadMode> = self.classes().iter().flat_map(|class| class.modes().iter().copied()).collect();
        modes.sort_unstable();
        modes.dedup();
        modes
    }
}

impl Class {
    /// The read modes the class allows.
    pub fn modes(self) -> &'static [ReadMode] {
        use ReadMode::*;
        match self {
            Class::Whole => &[Key, Iteration, Len, First, Last],
            Class::AccountKeyed | Class::PointLookup => &[Key],
            Class::MarketKeyed => &[Key, Iteration, Len],
            Class::CountedWalk => &[Iteration, First, Last],
            Class::ContiguousQueue => &[Key, Iteration, Len, First, Last],
            Class::EmptinessByCount => &[Len],
            Class::Scan | Class::CountedGroup => &[Iteration],
        }
    }
}

impl fmt::Display for LeafKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?} (kind {})", self.byte())
    }
}

/// The kind of leaf each keyed collection's reads are of, by the collection's name in a unit's reads
/// (`machine::UnitReads`): an account's reads are of its own leaf, and its positions, orders and other entries are
/// complete through it and its count leaf.
pub fn collection_kind(collection: &str) -> Option<LeafKind> {
    use LeafKind::*;
    Some(match collection {
        "markets" => Market,
        "accounts" => Account,
        "credited_refs" => CreditedRef,
        "staking_refs" => StakingRef,
        "request_nonces" => RequestNonce,
        "request_buckets" => RequestBuckets,
        "period_results" => PeriodResult,
        "entitlements" => Entitlement,
        "corporate_actions" => CorporateAction,
        "corporate_refs" => CorporateRef,
        "corporate_holdings" => CorporateHolding,
        "emission_ledgers" => EmissionLedger,
        "deposits" => Receipt,
        "deposit_transactions" => ReceiptIndex,
        "legacy_deposits" => LegacyPrincipal,
        "reversed_deposits" => ReversedDeposits,
        "withdrawal_queue" => QueuedWithdrawal,
        "withdrawal_approvals" => WithdrawalApproval,
        "staked" => Staked,
        "distributions" => Distribution,
        "awards" => Award,
        "session_keys" => SessionKeys,
        "toxicity_scores" => ToxicityScore,
        "markout_spreads" => MarkoutSpread,
        "volumes" => VolumeBook,
        "sub_accounts" => SubAccount,
        "eligibility" => Eligibility,
        "held_deposits" => HeldDeposit,
        "pending_deposits" => PendingDeposit,
        "markouts" => Markout,
        "markups" | "launch_bands" | "proposed_listings" => MarketBounds,
        "note_holdings" => NoteHolding,
        "note_queue" => NoteRedemption,
        "custody_pending" => PendingReceipt,
        "custody_holds" => TerminalHold,
        "custody_above" => AboveFrontier,
        "custody_by_id" => ReceiptsAtId,
        "custody_missing" => MissingRun,
        "custody_unheld" => UnheldPrincipal,
        "custody_legacy" => LegacyCount,
        "custody_tickets" => WithdrawalTicket,
        "lodged" => Lodged,
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
