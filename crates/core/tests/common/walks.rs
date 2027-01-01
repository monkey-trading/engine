//! The walks of an activation's migration over the engine's populations, each taking one member a unit, and the
//! units an activation takes at each.

use std::collections::BTreeMap;

use engine_core::machine::MigrationStep;
use engine_core::protocol::ProtocolVersion;

/// Each step that walks a population, the version whose activation runs it and the collection it walks, by its place
/// in the engine's encoding. The walks over the derived receipt indexes, `V38`'s and `V77`'s first, are left out, as
/// nothing encodes them, and so is `V20`'s walk of the credited references, which only an activation starting deposit
/// finality outside the custody finality activation runs.
pub const WALKS: [(MigrationStep, ProtocolVersion, &str); 32] = {
    use MigrationStep as S;
    use ProtocolVersion as V;
    [
        (S::TerminalHolds, V::V26, "/deposits"),
        (S::TerminalConflicts, V::V26, "/deposits"),
        (S::EightByteHolds, V::V124, "/held_deposits"),
        (S::EightBytePending, V::V124, "/pending_deposits"),
        (S::UnbackedHolds, V::DEPOSIT_RECEIPTS_FROM, "/held_deposits"),
        (S::UnbackedPending, V::DEPOSIT_RECEIPTS_FROM, "/pending_deposits"),
        (S::StakedTotal, V::V90, "/staked"),
        (S::QueuedMarkouts, V::V11, "/markouts"),
        (S::SessionQuotes, V::V21, "/markets"),
        (S::DivergenceShares, V::V13, "/markets"),
        (S::WithdrawalCash, V::V22, "/accounts"),
        (S::IntroductionBudgets, V::V42, "/session_keys"),
        (S::StressFloors, V::V46, "/markets"),
        (S::StressLevels, V::V46, "/markets"),
        (S::ExitHolds, V::V77, "/held_deposits"),
        (S::PendingRecords, V::V91, "/pending_deposits"),
        (S::HeldRecords, V::V91, "/held_deposits"),
        (S::LaunchBands, V::V52, "/markets"),
        (S::ScoreMarkouts, V::V54, "/markouts"),
        (S::MarkoutFloors, V::V54, "/markets"),
        (S::ToxicityScores, V::V54, "/accounts"),
        (S::BoundListings, V::V58, "/operator_bounds/proposed_listings"),
        (S::MarkoutIntervals, V::V63, "/markout_spreads"),
        (S::HoldClocks, V::V55, "/accounts"),
        (S::OpeningLots, V::V59, "/accounts"),
        (S::WeekendCloses, V::V60, "/markets"),
        (S::PriceRuleBounds, V::V76, "/markets"),
        (S::LevelDistances, V::V79, "/markets"),
        (S::LevelListings, V::V79, "/operator_bounds/proposed_listings"),
        (S::GuaranteedStops, V::V97, "/markets"),
        (S::OwnerStanding, V::V98, "/sub_accounts"),
        (S::KnockOuts, V::V103, "/markets"),
    ]
};

/// Holds `units`, the units an applied activation from `from` to `to` started at each step of its migration, to one
/// for each of the `entries` of the collection each walk it runs takes, `V90`'s only with `staking` initialised, and to
/// none at a step `WALKS` leaves out but for the walks it leaves out, which `label` names in a failure.
pub fn assert_walks(
    units: &BTreeMap<MigrationStep, u64>,
    (from, to): (ProtocolVersion, ProtocolVersion),
    staking: bool,
    entries: impl Fn(&str) -> u64,
    label: &str,
) {
    for step in units.keys() {
        assert!(WALKS.iter().any(|(walk, _, _)| walk == step) || is_uncounted_walk(*step), "{label}: {step:?}");
    }
    for (step, version, collection) in WALKS {
        let runs = from < version && to >= version && (step != MigrationStep::StakedTotal || staking);
        let expected = if runs { entries(collection) } else { 0 };
        assert_eq!(units.get(&step).copied().unwrap_or(0), expected, "{label}: {step:?} over {collection}");
    }
}

/// Whether `step` walks what `WALKS` leaves out: the credited references and the derived receipt indexes.
pub fn is_uncounted_walk(step: MigrationStep) -> bool {
    matches!(step, MigrationStep::LegacyCredits | MigrationStep::DuplicateReceipts | MigrationStep::ExitCredits)
}
