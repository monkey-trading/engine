//! A step's witness gives each corporate action's holders whole, as many as the action's leaf counts (`witness`): every
//! unit of a session that captures a dividend's and a split's holders together, then pays the dividend and applies the
//! split at one open, proves from its witness, and one that leaves out an action's holders the unit reads, or one of
//! them, is refused as incomplete; each unit of `V118`'s activation splitting a snapshot proves from its witness too;
//! and the witness the builder gives at once reaches every holding a unit writes or removes by key.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

use engine_core::command::AdminCommand;
use engine_core::machine::{Phase, Read, ReadMode};
use engine_core::merkle::corporate_holding_key;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;
use engine_core::witness::{Builder, Keep, WitnessError};

use crate::common::witness::{Unit, prove_log};
use crate::support::{
    capture_at, dividend, ex_open, friday_close, genesis, holders, next_ex_open, next_friday_close, schedule, split,
    tick,
};

#[test]
fn a_payment_and_a_split_prove_from_witnesses_that_give_each_action_s_holders_whole() {
    let mut h = genesis(ProtocolVersion::LATEST);
    let clients = holders(&mut h, 3);
    schedule(&mut h, dividend("next-cash", next_friday_close(), next_ex_open()));
    schedule(&mut h, split("next-split", 2, 1, next_friday_close(), next_ex_open()));
    capture_at(&mut h, next_friday_close(), 3);
    tick(&mut h, next_ex_open());
    assert!(h.engine.corporate_actions().is_empty());
    let holder = serde_json::to_value(clients[0].0.account).expect("an address encodes");
    let holder = holder.as_str().expect("as a string").to_owned();
    let (mut read, mut refused, mut reached) = (BTreeSet::new(), 0, 0);
    let proved = prove_log(&h.log, |unit| {
        reached += reaches_holdings(unit);
        for id in groups_read(&unit.outcome.report.reads.reads) {
            // Without the action's holders, or with one of them left out, the step refuses the unit's read of them.
            for path in [vec!["corporate_holdings", id.as_str()], vec!["corporate_holdings", id.as_str(), &holder]] {
                let pruned = unit.witness.without(&path).unwrap_or_else(|| panic!("{path:?} is given"));
                let outcome = catch_unwind(AssertUnwindSafe(|| pruned.step(unit.input)));
                let incomplete = WitnessError::Incomplete("corporate_holdings".into());
                assert!(matches!(&outcome, Ok(Err(e)) if *e == incomplete), "{path:?} left out: {outcome:?}");
                refused += 1;
            }
            read.insert(id);
        }
    });
    assert!(read.contains("next-cash") && read.contains("next-split"), "{read:?}");
    assert!(proved.sparse > 0 && refused >= 4, "{refused} refused: {proved:?}");
    // Each action's three holders written at the capture and taken at the open.
    assert_eq!(reached, 12, "holdings written or removed by key");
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
    let proved = prove_log(&h.log, |unit| {
        if unit.input.sequenced().seq == activation && unit.outcome.report.phase == Phase::Early {
            walked += 1;
            moved += reaches_holdings(unit);
            let keep = Keep { holding_keys: BTreeSet::new(), ..unit.keep.clone() };
            missed += written_holdings(unit).iter().filter(|holding| !reached(unit, &keep, holding)).count();
        }
    });
    // The activation's own unit, then one a holder, each writing that holder's leaf.
    assert_eq!((walked, moved, proved.activation), (4, 3, 0), "{proved:?}");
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

/// Each corporate action whose holders `reads` read whole, by the group a read names.
fn groups_read(reads: &[Read]) -> Vec<String> {
    reads
        .iter()
        .filter(|read| read.collection == "corporate_holdings" && read.mode == ReadMode::Iteration)
        .filter_map(|read| read.key.as_deref().and_then(|key| serde_json::from_str(key).ok()))
        .collect()
}
