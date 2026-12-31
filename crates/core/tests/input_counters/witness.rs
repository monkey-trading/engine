//! The node's `InitInputCounters` of a vault counter reads every receipt above the finalised frontier. Its witness
//! must give every receipt the root holds, so a witness that leaves out the receipt that carries no event is rejected.

use engine_core::command::{AdminCommand, Command};
use engine_core::inputs::{InputCounter, InputCounters};
use engine_core::witness::WitnessError;

use crate::common::witness::{prove_log, quiet_missing};
use crate::support::{harness, init};
use crate::vault::{credit, event, receipt};

#[test]
fn a_witness_of_the_vault_counter_that_leaves_out_a_receipt_is_refused() {
    quiet_missing();
    let mut h = harness();
    let (counted, unrecorded) = (receipt(0, event(0, None)), receipt(1, None));
    credit(&mut h, &counted);
    credit(&mut h, &unrecorded);
    let vault = InputCounters { vault: Some(InputCounter::default()), ..InputCounters::default() };
    let refused = init(&mut h, vault);
    assert!(matches!(refused.as_slice(), [engine_core::event::Event::AdminRejected { .. }]), "{refused:?}");
    let (mut scanned, mut dropped) = (0, 0);
    prove_log(&h.log, |unit| {
        let Command::Admin(AdminCommand::InitInputCounters(_)) = &unit.input.sequenced().cmd else { return };
        // Each unit that scans the receipts reads them whole.
        if !unit.outcome.report.reads.reads.iter().any(|read| read.collection == "deposits" && read.key.is_none()) {
            return;
        }
        scanned += 1;
        for path in unit.witness.members().into_iter().filter(|path| path[0] == "deposits") {
            let path: Vec<&str> = path.iter().map(String::as_str).collect();
            let pruned = unit.witness.without(&path).expect("the witness gives the receipt");
            dropped += 1;
            let refusal = pruned.step(unit.input).err();
            assert_eq!(refusal, Some(WitnessError::Incomplete("deposits".into())), "without {path:?}");
        }
    });
    assert!(scanned > 0 && dropped >= 2, "{scanned} units scanned the receipts, {dropped} omissions refused");
}
