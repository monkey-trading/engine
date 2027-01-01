use super::*;
use crate::checkpoints::DepositCoverage;
use crate::log::Checkpoint;
use engine_core::Fixed;
use engine_core::eip712::B256;
use engine_core::staking::UsdcUnits;

const CAP: u64 = 5;
/// The anchor, the vault's finalized checkpoint, at seq 10.
const A: u64 = 10;

/// A main checkpoint P covering two commands after the anchor, a main link over it each interval and a fallback link
/// over the anchor each interval, interleaved in the log, resume as two chains.
#[test]
fn a_main_chain_and_a_fallback_chain_beside_it_resume_apart() {
    let log = [work(A + 2, A), work(A + CAP, A), work(A + 2 + CAP, A + 2), work(A + 2 * CAP, A + CAP)];
    let resumed = resume(parent(A), &log, &[], Some(CAP)).unwrap();
    assert_eq!(resumed.tip, parent(A + 2 + CAP), "the main chain's tip");
    assert_eq!(resumed.chains.secure, parent(A));
    assert_eq!(resumed.chains.fallback, [parent(A + CAP), parent(A + 2 * CAP)]);
    assert_eq!(seqs(&resumed.work), [A + 2, A + CAP, A + 2 + CAP, A + 2 * CAP], "every live one, in seq order");
}

/// A checkpoint over the fallback chain's tip covering fewer commands than the cap is the main chain's move onto it,
/// after P was superseded: P and what was signed over it are not resumed.
#[test]
fn a_move_onto_the_fallback_chain_drops_the_main_chain_past_secure() {
    let log = [work(A + 2, A), work(A + CAP, A), work(A + 2 + CAP, A + 2), work(A + 2 * CAP, A + CAP)];
    let moved = [&log[..], &[work(A + 2 * CAP + 1, A + 2 * CAP)]].concat();
    let resumed = resume(parent(A), &moved, &[], Some(CAP)).unwrap();
    assert_eq!(resumed.tip, parent(A + 2 * CAP + 1));
    assert_eq!(resumed.chains, Chains::new(parent(A + 2 * CAP)));
    assert_eq!(seqs(&resumed.work), [A + CAP, A + 2 * CAP, A + 2 * CAP + 1]);
}

/// The next checkpoint over a superseded one's parent drops it, as with no fallback chain; with no cap, a checkpoint
/// over an earlier one is always that.
#[test]
fn a_checkpoint_over_an_earlier_main_one_supersedes_those_after_it() {
    let log = [work(A + 2, A), work(A + 3, A)];
    let resumed = resume(parent(A), &log, &[], Some(CAP)).unwrap();
    assert_eq!((resumed.tip, seqs(&resumed.work)), (parent(A + 3), vec![A + 3]));
    let log = [work(A + 2, A), work(A + CAP, A)];
    let resumed = resume(parent(A), &log, &[], None).unwrap();
    assert_eq!((resumed.tip, seqs(&resumed.work)), (parent(A + CAP), vec![A + CAP]));
}

/// With P final, the anchor at P, a fallback link over the checkpoint before it, and what is over that link, are on
/// no live chain.
#[test]
fn a_fallback_chain_from_before_the_anchor_is_not_resumed() {
    let log = [work(A + CAP - 2, A - 2), work(A + CAP, A), work(A + 2 * CAP - 2, A + CAP - 2)];
    let resumed = resume(parent(A), &log, &[], Some(CAP)).unwrap();
    assert_eq!((resumed.tip, seqs(&resumed.work)), (parent(A + CAP), vec![A + CAP]));
}

/// A checkpoint past the cap from the anchor, which a release before the rebuilt links signed and the store refuses
/// for good, drops none of the links rebuilt over the anchor, nor the checkpoint over the last of them.
#[test]
fn a_checkpoint_past_the_cap_drops_no_rebuilt_link() {
    let log = [work(A + CAP, A), work(A + CAP + 2, A), work(A + 2 * CAP, A + CAP), work(A + 2 * CAP + 1, A + 2 * CAP)];
    let resumed = resume(parent(A), &log, &[], Some(CAP)).unwrap();
    assert_eq!(resumed.tip, parent(A + 2 * CAP + 1));
    assert_eq!(seqs(&resumed.work), [A + CAP, A + 2 * CAP, A + 2 * CAP + 1], "the links and the checkpoint over them");
}

/// Main links that each cover exactly the cap move `secure` along: no fallback chain is due beside them.
#[test]
fn full_main_links_move_secure_along() {
    let log = [work(A + CAP, A), work(A + 2 * CAP, A + CAP)];
    let resumed = resume(parent(A), &log, &[], Some(CAP)).unwrap();
    assert_eq!(resumed.chains, Chains::new(parent(A + 2 * CAP)));
}

/// A checkpoint entry the log lacks that a gap's edge proved extends the main chain where it stands: a checkpoint over
/// it continues it, and a replacement naming it supersedes those after it. One proved before the anchor is not resumed.
#[test]
fn a_checkpoint_a_gaps_edge_proved_extends_the_main_chain_and_a_replacement_may_name_it() {
    let proved = [parent(A - 1), parent(A + 2)];
    let log = [work(A + 3, A + 2), work(A + 4, A + 2)];
    let resumed = resume(parent(A), &log, &proved, Some(CAP)).unwrap();
    assert_eq!((resumed.tip, seqs(&resumed.work)), (parent(A + 4), vec![A + 4]), "the replacement over it");
    let resumed = resume(parent(A), &log[..1], &proved, Some(CAP)).unwrap();
    assert_eq!((resumed.tip, seqs(&resumed.work)), (parent(A + 3), vec![A + 3]), "the checkpoint over it");
    let resumed = resume(parent(A), &[], &proved, Some(CAP)).unwrap();
    assert_eq!((resumed.tip, resumed.work.len()), (parent(A + 2), 0), "the proved one is the main chain's tip");
}

// ── Helpers ──

/// The checkpoint at `seq` as a parent.
fn parent(seq: u64) -> CheckpointParent {
    CheckpointParent { has_checkpoint: true, seq, root: B256::from([seq as u8; 32]) }
}

/// Work for a checkpoint at `seq` over the one at `over`.
fn work(seq: u64, over: u64) -> Work {
    Work {
        checkpoint: Checkpoint {
            parent: Some(parent(over)),
            seq,
            root: parent(seq).root.to_string(),
            signature: String::new(),
            pq_signature: None,
            signer: format!("0x{}", "11".repeat(20)),
            domain: None,
            deferred_withdrawals: true,
            v3: None,
        },
        liabilities: Fixed::ZERO,
        deposits: 0,
        distributed: UsdcUnits(0),
        authorized: Fixed::ZERO,
        coverage: DepositCoverage::Canonical,
    }
}

fn seqs(works: &[Work]) -> Vec<u64> {
    works.iter().map(|work| work.checkpoint.seq).collect()
}
