//! `price_wait_budget` with a clean seal held into place at every batch's end (`journal::hold`), where a node holds
//! one every `CLEAN_INTERVAL` under flow: the batches after its command wait for their sync while it signs, and the
//! prices behind them are stamped on, so they wait no more than the budget's.

use super::{ACCOUNTS, Rig, hold_price_wait};
use crate::common::rerun::rerun_once;
use crate::sequencer::resting_bench;

#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn clean_seal_price_wait_budget() {
    rerun_once("clean_seal_price_wait_budget", || {
        let mut rig = Rig::new("wait-clean-seal");
        resting_bench::place(&mut rig, &mut 0, ACCOUNTS, resting_bench::OUT_OF_REACH);
        rig.activate_latest();
        rig.seq.hold_every_batch();
        hold_price_wait(rig);
    });
}
