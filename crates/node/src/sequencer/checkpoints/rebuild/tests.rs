//! The live state's bound on the deposits a rebuilt link leaves uncounted.

use std::time::Duration;

use super::*;
use crate::custody::ScanTime;
use crate::log::{Assignment, CheckpointParent, CheckpointV3};
use crate::sequencer::InputHold;
use crate::sequencer::checkpoints::inputs::INPUT_LAG_MARGIN;
use crate::sequencer::replay::links::{ChainUncounted, Uncounted};
use engine_core::inputs::InputSource;

/// A rebuilt link stamped at `stamp` seconds, with what the replay saw of the vault's deposits it leaves uncounted.
fn rebuilt(stamp: u64, vault: Option<Uncounted>) -> Rebuilt {
    let v3 = CheckpointV3 {
        prefix: B256::ZERO,
        stamp: stamp * 1_000,
        inputs: B256::ZERO,
        epoch: 1,
        assignment: Assignment::default(),
        seal_link: B256::ZERO,
        points: B256::ZERO,
    };
    let checkpoint = Checkpoint {
        parent: Some(CheckpointParent::default()),
        seq: 63,
        root: format!("{:#x}", B256::ZERO),
        signature: String::new(),
        pq_signature: None,
        signer: String::new(),
        domain: None,
        deferred_withdrawals: true,
        v3: Some(v3),
    };
    let work = Work::capture(checkpoint, Default::default(), &engine_core::Engine::new());
    Rebuilt {
        link: LinkEntry::sign(work, &EnclaveKey::test_key()).unwrap(),
        vault,
        chain: Vec::new(),
        count_through: Some(0),
        end: None,
    }
}

/// With no receipt from the link's vault count up, the block time the deposit scan has read through now bounds what
/// the link left uncounted. A link stamped past that time and the allowed lag, less the margin, is held, and one
/// stamped at it is not. A link whose state counts none of the vault's inputs, or a hold with no input proof, holds
/// nothing.
#[test]
fn a_links_uncounted_deposits_are_bounded_by_the_live_scan_time() {
    let inputs =
        InputHold { lag: Some(Duration::from_secs(3_600)), scanned: ScanTime::fixed(1_000), ..InputHold::default() };
    // An engine with its indexes, as the sequencer's is, holding no receipt.
    let mut engine = engine_core::Engine::new();
    engine.rebuild_transients();
    let last = 1_000 + 3_600 - INPUT_LAG_MARGIN.as_secs();
    let unseen = Some(Uncounted { count: 0, oldest: None });
    assert!(deposits_held(&engine, &inputs, &rebuilt(last + 1, unseen)).is_some(), "stamped past the lag");
    assert!(deposits_held(&engine, &inputs, &rebuilt(last, unseen)).is_none(), "stamped within it");
    assert!(deposits_held(&engine, &inputs, &rebuilt(last + 1, None)).is_none(), "no counter for the vault");
    let unproven = InputHold { lag: None, ..inputs.clone() };
    assert!(deposits_held(&engine, &unproven, &rebuilt(last + 1, unseen)).is_none(), "no input proof");
}

/// A receipt the replay saw after the link's seq, which the frontier has since covered so the live state no longer
/// holds it, still bounds what the link left uncounted, though the scan has read far past it.
#[test]
fn a_receipt_the_replay_saw_after_the_links_seq_holds_it() {
    let inputs =
        InputHold { lag: Some(Duration::from_secs(3_600)), scanned: ScanTime::fixed(100_000), ..InputHold::default() };
    let mut engine = engine_core::Engine::new();
    engine.rebuild_transients();
    let last = 1_000 + 3_600 - INPUT_LAG_MARGIN.as_secs();
    let seen = Some(Uncounted { count: 0, oldest: Some(1_000) });
    assert!(deposits_held(&engine, &inputs, &rebuilt(last + 1, seen)).is_some(), "stamped past the receipt's lag");
    assert!(deposits_held(&engine, &inputs, &rebuilt(last, seen)).is_none(), "stamped within it");
}

/// A rebuilt link leaves out the first event of each chain contract it counts. The time of that event, as a mirrored
/// command after the link names it, or else the live frontier's, bounds it: one emitted more than the allowed lag, less
/// the margin, before the link's stamp holds the link, whatever the frontier at the link's own state was.
#[test]
fn a_links_uncounted_chain_events_are_bounded_by_the_first_seen_or_the_live_frontier() {
    let inputs = InputHold { lag: Some(Duration::from_secs(3_600)), ..InputHold::default() };
    let last = 1_000 + 3_600 - INPUT_LAG_MARGIN.as_secs();
    let with = |stamp, oldest| {
        let mut link = rebuilt(stamp, None);
        link.chain = vec![ChainUncounted { source: InputSource::Staking, count: 4, oldest }];
        link
    };
    assert!(chain_held(1_000, &inputs, &with(last + 1, None)).is_some(), "a live frontier past the lag");
    assert!(chain_held(1_000, &inputs, &with(last, None)).is_none(), "stamped within it");
    assert!(chain_held(1_000_000, &inputs, &with(last + 1, None)).is_none(), "the frontier has moved on");
    assert!(chain_held(1_000_000, &inputs, &with(last + 1, Some(1_000))).is_some(), "an event the replay saw");
    assert!(chain_held(1_000, &inputs, &rebuilt(last + 1, None)).is_none(), "no chain contract counted");
    let unproven = InputHold { lag: None, ..inputs };
    assert!(chain_held(1_000, &unproven, &with(last + 1, None)).is_none(), "no input proof");
}
