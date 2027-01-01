//! The steps of an activation's migration, in the order they run, and what each walk walks.

use serde::{Deserialize, Serialize};

use crate::protocol::ProtocolVersion;

/// A step of an activation's migration, in the order they run. A step named for a walk takes one member a unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationStep {
    /// Deposit finality's preconditions, walking the credited references for a legacy one when they need it.
    LegacyCredits,
    /// The version, the keys it needs recorded and the parameters and listings as the activation leaves them.
    Checks,
    /// From `V26`, every receipt, noting the transactions under a terminal hold, then every receipt again for a live
    /// one of such a transaction.
    TerminalHolds,
    TerminalConflicts,
    /// An activation that crosses `V124` reads every held deposit, then every pending deposit, for one whose reference
    /// is eight bytes long.
    EightByteHolds,
    EightBytePending,
    /// An activation that crosses `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` reads every held deposit, then every pending
    /// deposit. It looks for one that no recorded receipt backs, in either of these cases:
    /// - the log requires custody receipts for deposits;
    /// - a receipt is recorded under the deposit's reference.
    UnbackedHolds,
    UnbackedPending,
    /// From `V31`, the payout capacity less the distributions already allocated.
    DistributionCash,
    /// From `V90`, the total staked, summed over each account's stake.
    StakedTotal,
    /// The custody finality activation's legacy credits, in one unit: it refuses the whole list or locks it, after
    /// checking the list covers every legacy credit once, which needs the list whole.
    LegacyLocks,
    /// From `V11`, each markout queued before it.
    QueuedMarkouts,
    /// From `V21`, each market's quotes from outside the session open now.
    SessionQuotes,
    /// From `V13`, the widest divergence bound over the markets, then the triggers' shares of it.
    DivergenceShares,
    /// From `V22`, the payout capacity, summed over the accounts.
    WithdrawalCash,
    /// The tree `V27`, `V38` and `V43` discard, `V35`'s launch rates, and the capacity and total checked above.
    RatesAndTotals,
    /// From `V38`, each deposit id's duplicate live receipts.
    DuplicateReceipts,
    /// From `V42`, each account's session-key introduction budget.
    IntroductionBudgets,
    /// From `V46`, each market's stress floor, then the global floor, then each market's level.
    StressFloors,
    GlobalFloor,
    StressLevels,
    /// From `V77`, each unfinalised receipt's credit leaf, then each held deposit's.
    ExitCredits,
    ExitHolds,
    /// From `V91`, each pending deposit's record leaf, then each held deposit's.
    PendingRecords,
    HeldRecords,
    /// From `V52`, the stress levels' size multipliers, then each market's bands and launch bands.
    SizeMultipliers,
    LaunchBands,
    /// From `V53`, the notices the kept rotation sets carry.
    KeptNotices,
    /// From `V54`, each queued markout, each listing's markout floor and each account's score, then the score tiers.
    ScoreMarkouts,
    MarkoutFloors,
    ToxicityScores,
    ScoreTiers,
    /// From `V58`, the markout floor of each listing a ceiling adoption binds, then of the pending adoption's.
    BoundListings,
    /// From `V63`, each market's open markout interval.
    MarkoutIntervals,
    /// From `V55`, the profit fee and its curve, then each held position's open time.
    HoldCurve,
    HoldClocks,
    /// From `V59`, the tier table, then each held position's opening lot; then the tier rules of `V64` to `V68`.
    TierTable,
    OpeningLots,
    TierRules,
    /// From `V60`, each market's weekend gap.
    WeekendCloses,
    /// From `V62` and `V65`, the house loss window and when drawn turns name the operator.
    LossAndTurns,
    /// From `V76`, each market's launch price rules, then the corporate bounds and the last rollover.
    PriceRuleBounds,
    CorporateBounds,
    /// From `V79`, each market's minimum level distance, then each bound listing's, then the pending adoption's.
    LevelDistances,
    LevelListings,
    /// From `V81` and `V92`, the launch grid and the carried frontier.
    GridAndFrontier,
    /// From `V97`, each market's launch guaranteed stop.
    GuaranteedStops,
    /// From `V98`, each sub-account's standing joined to its owner's.
    OwnerStanding,
    /// From `V103`, each knock-out market's underlying state.
    KnockOuts,
    /// From `V107`, the launch binary parameters.
    Binaries,
    /// From `V115`, the sessions' refresh time, at the activation's stamp where no refresh has set it.
    SessionsRefresh,
    /// The version put in force, the time in office it starts and the derived indexes rebuilt.
    Tail,
}

/// What a walk walks, which its cursor names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Walks {
    Accounts,
    Markets,
    References,
    Ids,
    /// A queue taken from its head, with no cursor.
    Queue,
}

impl MigrationStep {
    /// Every step, in the order they run, each at its own discriminant.
    pub(super) const ORDER: [MigrationStep; 52] = {
        use MigrationStep as S;
        [
            S::LegacyCredits,
            S::Checks,
            S::TerminalHolds,
            S::TerminalConflicts,
            S::EightByteHolds,
            S::EightBytePending,
            S::UnbackedHolds,
            S::UnbackedPending,
            S::DistributionCash,
            S::StakedTotal,
            S::LegacyLocks,
            S::QueuedMarkouts,
            S::SessionQuotes,
            S::DivergenceShares,
            S::WithdrawalCash,
            S::RatesAndTotals,
            S::DuplicateReceipts,
            S::IntroductionBudgets,
            S::StressFloors,
            S::GlobalFloor,
            S::StressLevels,
            S::ExitCredits,
            S::ExitHolds,
            S::PendingRecords,
            S::HeldRecords,
            S::SizeMultipliers,
            S::LaunchBands,
            S::KeptNotices,
            S::ScoreMarkouts,
            S::MarkoutFloors,
            S::ToxicityScores,
            S::ScoreTiers,
            S::BoundListings,
            S::MarkoutIntervals,
            S::HoldCurve,
            S::HoldClocks,
            S::TierTable,
            S::OpeningLots,
            S::TierRules,
            S::WeekendCloses,
            S::LossAndTurns,
            S::PriceRuleBounds,
            S::CorporateBounds,
            S::LevelDistances,
            S::LevelListings,
            S::GridAndFrontier,
            S::GuaranteedStops,
            S::OwnerStanding,
            S::KnockOuts,
            S::Binaries,
            S::SessionsRefresh,
            S::Tail,
        ]
    };

    /// The step after this one; none after the tail.
    pub(super) fn next(self) -> Option<MigrationStep> {
        MigrationStep::ORDER.get(self as usize + 1).copied()
    }

    /// What the step walks, if it walks, and the version whose activation runs it.
    pub(super) fn walk(self) -> Option<(Walks, ProtocolVersion)> {
        use MigrationStep as S;
        use ProtocolVersion as V;
        let walk = match self {
            S::LegacyCredits => (Walks::References, V::V20),
            S::TerminalHolds | S::TerminalConflicts => (Walks::References, V::V26),
            S::EightByteHolds | S::EightBytePending => (Walks::References, V::V124),
            S::UnbackedHolds | S::UnbackedPending => (Walks::References, V::DEPOSIT_RECEIPTS_FROM),
            S::ExitCredits | S::ExitHolds => (Walks::References, V::V77),
            S::PendingRecords | S::HeldRecords => (Walks::References, V::V91),
            S::StakedTotal => (Walks::Accounts, V::V90),
            S::WithdrawalCash => (Walks::Accounts, V::V22),
            S::IntroductionBudgets => (Walks::Accounts, V::V42),
            S::ToxicityScores => (Walks::Accounts, V::V54),
            S::HoldClocks => (Walks::Accounts, V::V55),
            S::OpeningLots => (Walks::Accounts, V::V59),
            S::OwnerStanding => (Walks::Accounts, V::V98),
            S::SessionQuotes => (Walks::Markets, V::V21),
            S::DivergenceShares => (Walks::Markets, V::V13),
            S::StressFloors | S::StressLevels => (Walks::Markets, V::V46),
            S::LaunchBands => (Walks::Markets, V::V52),
            S::MarkoutFloors => (Walks::Markets, V::V54),
            S::BoundListings => (Walks::Markets, V::V58),
            S::MarkoutIntervals => (Walks::Markets, V::V63),
            S::WeekendCloses => (Walks::Markets, V::V60),
            S::PriceRuleBounds => (Walks::Markets, V::V76),
            S::LevelDistances | S::LevelListings => (Walks::Markets, V::V79),
            S::GuaranteedStops => (Walks::Markets, V::V97),
            S::KnockOuts => (Walks::Markets, V::V103),
            S::DuplicateReceipts => (Walks::Ids, V::V38),
            S::QueuedMarkouts => (Walks::Queue, V::V11),
            S::ScoreMarkouts => (Walks::Queue, V::V54),
            S::Checks
            | S::DistributionCash
            | S::LegacyLocks
            | S::RatesAndTotals
            | S::GlobalFloor
            | S::SizeMultipliers
            | S::KeptNotices
            | S::ScoreTiers
            | S::HoldCurve
            | S::TierTable
            | S::TierRules
            | S::LossAndTurns
            | S::CorporateBounds
            | S::GridAndFrontier
            | S::Binaries
            | S::SessionsRefresh
            | S::Tail => return None,
        };
        Some(walk)
    }
}
