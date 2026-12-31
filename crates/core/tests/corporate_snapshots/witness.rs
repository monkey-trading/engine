//! A step's witness gives each holding of a corporate action that a unit reads as it goes through the holdings
//! (`witness`).
//!
//! A session captures a dividend's and a split's holders together, one holder per unit. It then pays the dividend and
//! applies the split at one open, each going through the holdings one per unit. The split also checks and scales a
//! fill's markout that is still pending. Every unit of the session proves from its witness. A witness that leaves out
//! the holding its unit reads is rejected. A witness that leaves a holder's position undecided ends the step.
//!
//! Each unit of `V118`'s activation that splits a snapshot also proves from its witness. The first witness the builder
//! gives, before any retry adds a key, reaches every holding that a unit writes or removes by key.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

use engine_core::command::AdminCommand;
use engine_core::event::Event;
use engine_core::machine::{Phase, Read, ReadMode};
use engine_core::merkle::corporate_holding_key;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, Side};
use engine_core::witness::{Builder, Keep};

use crate::common::AAPL;
use crate::common::close_spread::trade;
use crate::common::witness::{Unit, prove_log};
use crate::support::{
    PRICE, capture_at, dividend, ex_open, friday_close, genesis, holders, next_ex_open, next_friday_close, schedule,
    split, tick,
};

#[test]
fn a_payment_and_a_split_prove_from_witnesses_that_give_each_holding_they_walk() {
    let mut h = genesis(ProtocolVersion::LATEST);
    let clients = holders(&mut h, 3);
    schedule(&mut h, dividend("next-cash", next_friday_close(), next_ex_open()));
    schedule(&mut h, split("next-split", 2, 1, next_friday_close(), next_ex_open()));
    // A fill just before the close leaves its markout pending until the open's markout pass, after the split.
    h.advance_to(next_friday_close() - 2_000);
    h.price(AAPL, PRICE);
    let events = trade(&mut h, &clients[0].0, AAPL, Side::Buy, "1", PRICE);
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    capture_at(&mut h, next_friday_close(), 3);
    tick(&mut h, next_ex_open());
    assert!(h.engine.corporate_actions().is_empty());
    let (mut walked, mut refused, mut markouts, mut reached) = (BTreeSet::new(), 0, 0, 0);
    let mut undecided = BTreeSet::new();
    let proved = prove_log(&h.log, |unit| {
        // A capture and a split walk the market's holders, an index built from the accounts given.
        undecided.extend(crate::common::forge::undecided_forgeries(unit));
        reached += reaches_holdings(unit);
        let reads = &unit.outcome.report.reads.reads;
        markouts += usize::from(reads.iter().any(|read| read.collection == "markouts" && read.mode == ReadMode::Key));
        for (id, account) in holdings_walked(reads) {
            // Without the holding its unit walks to, the step refuses the witness.
            let path = ["corporate_holdings", id.as_str(), account.as_str()];
            let pruned = unit.witness.without(&path).unwrap_or_else(|| panic!("{path:?} is given"));
            let outcome = catch_unwind(AssertUnwindSafe(|| pruned.step(unit.input)));
            assert!(matches!(outcome, Ok(Err(_)) | Err(_)), "{path:?} left out");
            refused += 1;
            walked.insert(id);
        }
    });
    assert!(walked.contains("next-cash") && walked.contains("next-split"), "{walked:?}");
    assert!(markouts > 0, "the split read the pending markout by its place");
    // The dividend checks and pays each of the three holders, and the split takes each holder's leaf.
    assert!(proved.sparse > 0 && refused >= 9, "{refused} refused: {proved:?}");
    // Each action's three holders written at the capture and taken at the open.
    assert_eq!(reached, 12, "holdings written or removed by key");
    assert!(undecided.contains(&AAPL), "a walk of AAPL's holders with a holder's position undecided: {undecided:?}");
}

#[test]
fn each_unit_of_the_activation_s_split_proves_from_its_witness() {
    let mut h = genesis(ProtocolVersion::V117);
    holders(&mut h, 3);
    schedule(&mut h, dividend("cash", friday_close(), ex_open()));
    capture_at(&mut h, friday_close(), 3);
    h.advance(60_000);
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V118 });
    let activation = h.log.last().expect("the activation").seq;
    tick(&mut h, ex_open());
    let (mut walked, mut moved, mut missed) = (0, 0, 0);
    let mut undecided = BTreeSet::new();
    let proved = prove_log(&h.log, |unit| {
        // Before `V118` a capture writes its snapshot from the market's holders index.
        undecided.extend(crate::common::forge::undecided_forgeries(unit));
        if unit.input.sequenced().seq == activation && unit.outcome.report.phase == Phase::Early {
            walked += 1;
            moved += reaches_holdings(unit);
            let keep = Keep { holding_keys: BTreeSet::new(), ..unit.keep.clone() };
            missed += written_holdings(unit).iter().filter(|holding| !reached(unit, &keep, holding)).count();
        }
    });
    // The activation's own unit, then one a holder, each writing that holder's leaf.
    assert_eq!((walked, moved, proved.activation), (4, 3, 0), "{proved:?}");
    assert!(undecided.contains(&AAPL), "a capture under V117 with a holder's position undecided: {undecided:?}");
    // A builder that left the keys out would leave some off the part's paths, so the check above can see it.
    assert!(missed > 0, "every split's holding is reached without the keys the builder collects");
}

/// How many holdings `unit` writes or removes by key, checking that the witness the builder gives before any retry adds
/// a key to its part reaches each one's leaf, so a capture of many holders needs no retry a holder.
fn reaches_holdings(unit: &Unit<'_>) -> usize {
    let holdings = written_holdings(unit);
    for holding in &holdings {
        assert!(reached(unit, unit.keep, holding), "{holding:?} off the paths");
    }
    holdings.len()
}

/// The holdings `unit` writes or removes by key.
fn written_holdings(unit: &Unit<'_>) -> Vec<(String, AccountId)> {
    let reads = unit.outcome.report.reads.reads.iter();
    reads
        .filter(|read| read.collection == "corporate_holdings" && read.mode == ReadMode::Key)
        .filter_map(|read| read.key.as_deref().and_then(|key| serde_json::from_str(key).ok()))
        .collect()
}

/// Whether the witness the builder gives for `unit` from `keep`, before any retry adds a key to its part, reaches the
/// leaf of `holding`.
fn reached(unit: &Unit<'_>, keep: &Keep, (id, account): &(String, AccountId)) -> bool {
    let lists = [unit.list.to_vec(), Vec::new()];
    let witness = Builder::new(unit.engine).witness(unit.continuation, lists, keep, &BTreeSet::new());
    witness.part().get(&corporate_holding_key(id, *account)).is_ok()
}

/// Each holding `reads` walked to, by its action's id and its account's address.
fn holdings_walked(reads: &[Read]) -> Vec<(String, String)> {
    reads
        .iter()
        .filter(|read| read.collection == "corporate_holdings" && read.mode == ReadMode::Iteration)
        .filter_map(|read| read.key.as_deref().and_then(|key| serde_json::from_str(key).ok()))
        .collect()
}
