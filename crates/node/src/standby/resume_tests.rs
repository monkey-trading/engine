//! The takeover's resume point over a copy that holds checkpoints of more than one key: the deepest checkpoint the
//! takeover signer's chain reaches from its own anchor, whichever other entries the copy holds beside them.

use engine_core::eip712::B256;

use super::*;
use crate::log::{Checkpoint, CheckpointParent, CheckpointV3};

/// The store's cap in these tests: each checkpoint that is not past it covers at most this many commands.
const CAP: u64 = 10;
/// The seq of the vault's latest checkpoint, the takeover's anchor.
const ANCHOR: u64 = 20;

/// The key the vault names, which signs the takeover's chain.
fn takeover_signer() -> AccountId {
    AccountId([7; 20])
}

/// The key that signed the entries the promoted key does not continue.
fn outgoing_signer() -> AccountId {
    AccountId([8; 20])
}

/// The root the test gives a checkpoint at `seq`.
fn root_at(seq: u64) -> B256 {
    B256::from([u8::try_from(seq).unwrap(); 32])
}

/// A checkpoint at `seq` over the checkpoint at `parent`, signed by `signer`, in signer epoch `epoch`.
fn checkpoint(seq: u64, parent: u64, signer: AccountId, epoch: u64) -> Checkpoint {
    let v3 = CheckpointV3 {
        prefix: B256::ZERO,
        stamp: 0,
        inputs: B256::ZERO,
        epoch,
        assignment: Default::default(),
        seal_link: B256::ZERO,
        points: B256::ZERO,
    };
    Checkpoint {
        parent: Some(CheckpointParent { has_checkpoint: true, seq: parent, root: root_at(parent) }),
        seq,
        root: format!("{:#x}", root_at(seq)),
        signature: String::new(),
        pq_signature: None,
        signer: signer.to_string(),
        domain: None,
        deferred_withdrawals: true,
        v3: Some(v3),
    }
}

/// The takeover the vault's latest checkpoint at `ANCHOR` gives, under the takeover signer.
fn takeover() -> Takeover {
    Takeover { seq: ANCHOR, root: format!("{:#x}", root_at(ANCHOR)), signer: takeover_signer() }
}

/// The resume point as the takeover's `(seq, root)`.
fn at(seq: u64) -> (u64, String) {
    (seq, format!("{:#x}", root_at(seq)))
}

/// The copy's entries in log order, each with whether it is a link, of a promoted key that rebuilt a link at the
/// anchor over another key's checkpoint entry there. After the anchor come the other key's checkpoint over it, which
/// a later seq keeps from replacing the promoted key's, the promoted key's checkpoint over the anchor, a link signed in
/// epoch 2 with a checkpoint over it, and the same link signed again in epoch 3. A checkpoint past the cap comes last.
fn copy() -> Vec<(Checkpoint, bool)> {
    let (promoted, outgoing) = (takeover_signer(), outgoing_signer());
    vec![
        (checkpoint(ANCHOR, ANCHOR - CAP, outgoing, 1), false),
        (checkpoint(ANCHOR, ANCHOR - CAP, promoted, 2), true),
        (checkpoint(25, ANCHOR, outgoing, 1), false),
        (checkpoint(30, ANCHOR, promoted, 2), false),
        (checkpoint(40, 30, promoted, 2), true),
        (checkpoint(49, 40, promoted, 2), false),
        (checkpoint(40, 30, promoted, 3), true),
        (checkpoint(52, 40, promoted, 3), false),
    ]
}

/// With another key's checkpoint entry and the takeover signer's link at the anchor, a link signed again in a later
/// epoch after it and a checkpoint past the cap, the resume point is the takeover signer's chain's tip: the link
/// signed again, not the checkpoint over its earlier copy, the checkpoint past the cap or the other key's checkpoint.
#[test]
fn the_resume_point_is_the_deepest_checkpoint_of_the_takeover_signers_chain() {
    assert_eq!(resume_over(copy(), &takeover()).unwrap(), at(40));
}

/// Each entry the chain passes over changes nothing by being in the copy, except the earlier copy of a link signed
/// again: without the later copy, the chain keeps the earlier one and the checkpoint over it.
#[test]
fn the_entries_the_chain_passes_over_leave_the_resume_point_where_it_was() {
    let without = |skipped: usize| {
        let held: Vec<_> =
            copy().into_iter().enumerate().filter(|(n, _)| *n != skipped).map(|(_, held)| held).collect();
        resume_over(held, &takeover()).unwrap()
    };
    assert_eq!(without(0), at(40), "another key's entry at the anchor, beside the takeover signer's link");
    assert_eq!(without(2), at(40), "the other key's checkpoint over the anchor");
    assert_eq!(without(7), at(40), "the checkpoint past the cap");
    assert_eq!(without(5), at(40), "the checkpoint over the link's earlier copy");
    assert_eq!(without(6), at(49), "no later copy of the link replaces its earlier one");
}

/// A copy whose only checkpoint at the anchor is another key's is refused, naming that key and not the vault's.
#[test]
fn another_keys_checkpoint_alone_at_the_anchor_is_no_anchor() {
    let refused = resume_over(copy().into_iter().take(1).collect(), &takeover()).unwrap_err();
    let text = refused.to_string();
    assert!(text.contains(&outgoing_signer().to_string()), "{text}");
    assert!(text.contains(&takeover_signer().to_string()), "{text}");
    let none = resume_over(Vec::new(), &takeover()).unwrap_err().to_string();
    assert!(none.contains("holds no checkpoint at the vault's latest seq 20"), "{none}");
}
