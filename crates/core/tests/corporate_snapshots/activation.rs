//! `V118`'s activation between a capture and its ex-date open: each snapshot captured before it moves into its
//! holders' leaves, one holder a unit in the order of the actions' ids and then the accounts, whole and unit by unit to
//! the same events and root; a snapshot of no holders takes a unit to count, an action not yet captured stays as it
//! is; and the dividend then pays from the leaves what it would have paid from the snapshot. From `V113` the split
//! follows `V114`'s relayout and `V116`'s count walk in the same phase.

use engine_core::command::{AdminCommand, Command};
use engine_core::corporate::CorporateAction;
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Phase};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, Millis};
use engine_core::{Engine, Fixed};

use crate::common::micro::Stepped;
use crate::common::weekend::{NIKKEI, chicago};
use crate::common::{Harness, USDJPY};
use crate::support::{
    assert_fresh, assert_no_holdings, both_ways, decoded, dividend, ex_open, friday_close, genesis, holders,
    next_ex_open, next_friday_close, schedule, split, tick,
};

/// The index's Friday close in Chicago, an hour after AAPL's in New York, and its Sunday open.
fn index_boundaries() -> (Millis, Millis) {
    (chicago(2026, 10, 23, 16, 0), chicago(2026, 10, 25, 17, 0))
}

/// A log at `version` with three AAPL holders, a dividend on AAPL and one on the index, which no account holds, both
/// captured, and a split on AAPL the next week, not yet captured; at Saturday noon.
fn captured(version: ProtocolVersion) -> Harness {
    let mut h = genesis(version);
    h.price(USDJPY, "150");
    h.price(NIKKEI, "40000");
    holders(&mut h, 3);
    let (close, open) = index_boundaries();
    let index = CorporateAction { market: NIKKEI, ..dividend("b-empty", close, open) };
    schedule(&mut h, dividend("a-cash", friday_close(), ex_open()));
    schedule(&mut h, index);
    schedule(&mut h, split("c-split", 2, 1, next_friday_close(), next_ex_open()));
    tick(&mut h, friday_close());
    tick(&mut h, close);
    h.advance_to(chicago(2026, 10, 24, 11, 0));
    h
}

#[test]
fn the_activation_splits_each_snapshot_one_holder_a_unit_whole_and_unit_by_unit() {
    let mut h = captured(ProtocolVersion::V117);
    let snapshot = |h: &Harness, id: &str| h.engine.corporate_actions()[id].quantities.clone();
    let before: Vec<_> = ["a-cash", "b-empty"].map(|id| snapshot(&h, id).expect("captured")).into();
    assert_eq!((before[0].len(), before[1].len()), (3, 0));
    let quantities = h.engine.captured_quantities("a-cash");
    let (events, units) = both_ways(&mut h, activation(ProtocolVersion::V118));
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    // The activation's own unit, then a unit for each of the three holders and one for the empty snapshot.
    assert_eq!(units.phases.iter().filter(|phase| **phase == Phase::Early).count() - 1, 4);
    for (id, holders) in [("a-cash", Some(3)), ("b-empty", Some(0)), ("c-split", None)] {
        let pending = &h.engine.corporate_actions()[id];
        assert_eq!((pending.holders, &pending.quantities), (holders, &None), "{id}");
    }
    assert_eq!(h.engine.captured_quantities("a-cash"), quantities);

    // The opens pay from the leaves what a log that stayed before the version pays from the snapshots.
    let mut stayed = captured(ProtocolVersion::V117);
    for at in [index_boundaries().1, ex_open()] {
        let (per_holder, kept) = (tick(&mut h, at), tick(&mut stayed, at));
        assert_eq!(corporate(&per_holder), corporate(&kept));
        assert!(!corporate(&per_holder).is_empty(), "{per_holder:?}");
    }
    assert!(h.engine.corporate_actions().keys().eq(["c-split"]));
    assert_fresh(&mut h);
    // The split captures its holders into their leaves, and takes them when it applies.
    tick(&mut h, next_friday_close());
    assert_eq!(h.engine.corporate_actions()["c-split"].holders, Some(3));
    let events = tick(&mut h, next_ex_open());
    assert!(events.iter().any(|e| matches!(e, Event::CorporateSplit { .. })), "{events:?}");
    assert!(h.engine.corporate_actions().is_empty());
    let held = quantities.iter().map(|(account, _)| *account);
    assert_no_holdings(&mut h, "c-split", held.clone());
    assert_no_holdings(&mut h, "a-cash", held);
    assert_fresh(&mut h);
    replays(&mut h);
}

/// One activation from `V113` moves the collections that take leaves of their own from `V114` and writes `V116`'s
/// count leaves, then splits each snapshot, in one early phase, whole and unit by unit to the same events and root,
/// each walk resumed from a rebuilt engine where the one before ends; the opens then pay as a log that stayed before
/// all three versions pays.
#[test]
fn an_activation_from_v113_runs_the_earlier_walks_then_splits_each_snapshot() {
    let early = |units: &Stepped| units.phases.iter().filter(|phase| **phase == Phase::Early).count() - 1;
    let mut walked = captured(ProtocolVersion::V113);
    let (_, earlier) = both_ways(&mut walked, activation(ProtocolVersion::V116));
    assert!(early(&earlier) > 1, "the markets' launch bounds move and the holders' counts are written");
    let mut h = captured(ProtocolVersion::V113);
    let start = decoded(&h.engine);
    let (events, units) = both_ways(&mut h, activation(ProtocolVersion::V118));
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    // The earlier walks' units, then one for each of the three holders and one for the empty snapshot.
    assert_eq!(early(&units), early(&earlier) + 4);
    // Where the earlier walks end the dividend keeps its whole snapshot, and the next unit moves its first holder.
    let input = CommandInput::new(h.log.last().expect("the activation").clone(), None);
    let walked_through = units.phases.iter().position(|phase| *phase == Phase::Early).expect("an early phase") + 1;
    let walked_through = (walked_through + early(&earlier)) as u64;
    for (step, left) in [(walked_through, 3), (walked_through + 1, 2)] {
        let mut stepped = decoded(&start);
        stepped.rebuild_transients();
        stepped.claim_at(&input, false, step).expect("a claim");
        let snapshot = stepped.corporate_actions()["a-cash"].quantities.as_ref().map(|held| held.len());
        assert_eq!(snapshot, Some(left), "after {step} units");
    }
    for (id, holders) in [("a-cash", Some(3)), ("b-empty", Some(0)), ("c-split", None)] {
        let pending = &h.engine.corporate_actions()[id];
        assert_eq!((pending.holders, &pending.quantities), (holders, &None), "{id}");
    }
    let mut stayed = captured(ProtocolVersion::V113);
    for at in [index_boundaries().1, ex_open()] {
        let (per_holder, kept) = (tick(&mut h, at), tick(&mut stayed, at));
        assert_eq!(corporate(&per_holder), corporate(&kept));
        assert!(!corporate(&per_holder).is_empty(), "{per_holder:?}");
    }
    assert_fresh(&mut h);
    replays(&mut h);
}

#[test]
fn on_a_market_with_2000_captured_holders_the_activation_takes_one_a_unit_and_claims_agree() {
    const HOLDERS: u32 = 2_000;
    let mut h = genesis(ProtocolVersion::V117);
    let clients = holders(&mut h, HOLDERS);
    schedule(&mut h, dividend("cash", friday_close(), ex_open()));
    tick(&mut h, friday_close());
    h.advance_to(friday_close() + 3_600_000);
    let start = decoded(&h.engine);
    let (_, units) = both_ways(&mut h, activation(ProtocolVersion::V118));
    assert_eq!(units.phases.iter().filter(|phase| **phase == Phase::Early).count() - 1, HOLDERS as usize);

    // Halfway through the walk, the root a tree kept up unit by unit gives is a fresh tree's, and the claim there is
    // the one a replay from the state before the command computes.
    let sequenced = h.log.last().expect("the activation").clone();
    let input = CommandInput::new(sequenced, None);
    let step = units.units / 2;
    let mut kept = decoded(&start);
    kept.rebuild_transients();
    kept.state_root();
    let (claim, halfway) = kept.claim_at(&input, false, step).expect("a claim");
    assert_eq!((halfway.units(), halfway.frames()[0].phase), (step, Phase::Early));
    assert_eq!(claim.root, decoded(&kept).state_root());
    let mut again = decoded(&start);
    again.rebuild_transients();
    assert_eq!(again.claim_at(&input, false, step).expect("a claim").0, claim);
    let walking = &kept.corporate_actions()["cash"];
    let rest = walking.quantities.as_ref().map_or(0, |rest| rest.len());
    assert!(walking.holders == Some(u64::from(HOLDERS)) && rest > 0 && rest < HOLDERS as usize, "{rest} left");
    // Halfway, the quantities are read across both layouts, each holder once.
    let mut held: Vec<_> = clients.iter().map(|(client, qty)| (client.account, *qty)).collect();
    held.sort_unstable_by_key(|(account, _)| *account);
    assert_eq!(kept.captured_quantities("cash"), held);

    // The open pays each of the 2,000 holders from its leaf.
    let events = tick(&mut h, ex_open());
    let paid: Vec<(AccountId, Fixed)> = events
        .iter()
        .filter_map(|e| match e {
            Event::CorporateDividend { account, quantity, .. } => Some((*account, *quantity)),
            _ => None,
        })
        .collect();
    assert_eq!(paid, held);
    assert_no_holdings(&mut h, "cash", held.iter().map(|(account, _)| *account));
    assert_fresh(&mut h);
    replays(&mut h);
}

/// The activation of `version`, unsigned.
fn activation(version: ProtocolVersion) -> Command {
    Command::Admin(AdminCommand::ActivateProtocol { version })
}

/// The corporate actions' own events among `events`: each payment and each action applied or failed.
fn corporate(events: &[Event]) -> Vec<&Event> {
    events
        .iter()
        .filter(|e| {
            matches!(
                e,
                Event::CorporateDividend { .. }
                    | Event::CorporateActionApplied { .. }
                    | Event::CorporateActionFailed { .. }
            )
        })
        .collect()
}

/// Checks the harness's log replays from genesis to the harness engine's root.
fn replays(h: &mut Harness) {
    let mut replayed = Engine::new();
    h.log.iter().for_each(|sequenced| drop(replayed.apply(sequenced).expect("the log replays")));
    assert_eq!(replayed.state_root(), h.engine.state_root());
}
