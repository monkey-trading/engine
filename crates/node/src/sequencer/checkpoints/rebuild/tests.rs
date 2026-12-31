//! The live state's bound on the deposits a rebuilt link leaves uncounted.

use std::time::Duration;

use super::*;
use crate::custody::ScanTime;
use crate::log::{Assignment, CheckpointParent, CheckpointV3};
use crate::sequencer::InputHold;
use crate::sequencer::checkpoints::inputs::INPUT_LAG_MARGIN;

/// A rebuilt link stamped at `stamp` seconds, whose state counted `vault_count` of the vault's inputs.
fn rebuilt(stamp: u64, vault_count: Option<u64>) -> Rebuilt {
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
    Rebuilt { link: LinkEntry::sign(work, &EnclaveKey::test_key()).unwrap(), vault_count }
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
    assert!(deposits_held(&engine, &inputs, &rebuilt(last + 1, Some(0))).is_some(), "stamped past the lag");
    assert!(deposits_held(&engine, &inputs, &rebuilt(last, Some(0))).is_none(), "stamped within it");
    assert!(deposits_held(&engine, &inputs, &rebuilt(last + 1, None)).is_none(), "no counter for the vault");
    let unproven = InputHold { lag: None, ..inputs.clone() };
    assert!(deposits_held(&engine, &unproven, &rebuilt(last + 1, Some(0))).is_none(), "no input proof");
}
