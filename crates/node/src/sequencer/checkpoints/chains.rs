//! The fallback chain: checkpoints that let a posting delay's backlog post even when the first checkpoint signed
//! after the last one the store must take goes stale.
//!
//! The store takes a checkpoint covering exactly its interval cap however old its stamp, so the main chain is safe
//! up to `Chains::secure`: the last final checkpoint, or one reached from it by such full links. The first main
//! checkpoint after it that covers fewer commands, a paced one say, the store refuses once its stamp is past the
//! tolerance, and every link signed over it with it. While one is signed, the gate also writes a link at exactly
//! the cap after `secure`, then after that link, and so on: the fallback chain. The worker posts the chain the
//! store's latest checkpoint extends. When the first main checkpoint after `secure` is final, the fallback chain is
//! dropped; when it is superseded, or a fallback link is final, the main chain moves onto the fallback chain and
//! what was signed over the superseded checkpoint is dropped. A seq takes one checkpoint entry, so the two chains
//! never sign two checkpoints at one seq, and each checkpoint commits to the root, prefix and seal link the log holds
//! at its seq. A fallback link due at a seq the main chain signs at is not signed, and the fallback chain then
//! falls behind for good, which happens only once a second checkpoint covering fewer commands than the cap has moved
//! the main chain's intervals; the gate rebuilds a missing link from the log (`rebuild`).
//!
//! After a move onto another chain the next main checkpoint is due at once (`marker_due`), covering fewer commands
//! than the cap, so a replay of the log tells the move from a fallback link (`recovery::chains`).

use crate::log::{Checkpoint, CheckpointParent};
use crate::sequencer::checkpoints::Gate;

/// The main chain's safe point and the fallback chain counted from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::sequencer) struct Chains {
    /// The newest main checkpoint the store takes whatever its stamp: the last final one, or one reached from it by
    /// links that each cover exactly the cap.
    pub secure: CheckpointParent,
    /// The fallback chain's links, oldest first, the first over `secure`.
    pub fallback: Vec<CheckpointParent>,
    /// The main chain moved onto another parent, and its next checkpoint is due at once.
    pub marker_due: bool,
}

impl Chains {
    /// Chains whose main chain is safe up to `secure`, with no fallback link.
    pub(in crate::sequencer) fn new(secure: CheckpointParent) -> Self {
        Self { secure, fallback: Vec::new(), marker_due: false }
    }

    /// The fallback chain's newest link, or `secure` before its first.
    pub(in crate::sequencer) fn tip(&self) -> CheckpointParent {
        self.fallback.last().copied().unwrap_or(self.secure)
    }

    /// Takes `next`, a main checkpoint signed over `parent`, which moves `secure` along when it extends it by exactly
    /// `max` commands.
    pub(in crate::sequencer) fn extend_main(&mut self, parent: CheckpointParent, next: CheckpointParent, max: u64) {
        if parent == self.secure && parent.interval_to(next.seq) == Some(max) {
            self.secure = next;
        }
    }

    /// Moves the main chain onto the fallback chain, whose links the store takes whatever their stamps, and returns
    /// the main chain's new tip.
    pub(in crate::sequencer) fn take_fallback(&mut self) -> CheckpointParent {
        self.secure = self.tip();
        self.fallback.clear();
        self.marker_due = true;
        self.secure
    }
}

impl Gate {
    /// Whether a checkpoint at `seq` is the fallback chain's next link: a main checkpoint after `secure` covers fewer
    /// commands than the cap, and `seq` is exactly the cap after the fallback chain's tip.
    pub(super) fn fallback_due(&self, seq: u64) -> bool {
        self.max_interval
            .is_some_and(|max| self.parent != self.chains.secure && self.chains.tip().interval_to(seq) == Some(max))
    }
}

/// `checkpoint` as a parent of the checkpoints signed over it.
/// Error cases:
/// - its root is not hex
pub(in crate::sequencer) fn as_parent(checkpoint: &Checkpoint) -> anyhow::Result<CheckpointParent> {
    Ok(CheckpointParent { has_checkpoint: true, seq: checkpoint.seq, root: checkpoint.root.parse()? })
}
