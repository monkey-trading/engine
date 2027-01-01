//! The follower's copy of the log as the checks read it.

use crate::standby::Follower;
use crate::watch::check::{Held, Shown};

impl Held for Follower {
    /// The seq of the replica's last command.
    fn last_seq(&self) -> Option<u64> {
        self.replica().last_seq()
    }

    /// The seq of the head the operator's last signed heartbeat named.
    fn operator_head(&self) -> Option<u64> {
        Follower::operator_head_seq(self)
    }

    /// The root a checkpoint entry of the copy holds at `seq`, which its replay checked, or the one the replica
    /// took as it passed the seq; asked for, and its entry kept, when the seq is not reached.
    fn root_at(&mut self, seq: u64) -> Shown {
        if let Some(root) = self.replica().root_at(seq) {
            return Shown::Is(root);
        }
        if self.last_seq().is_some_and(|tip| tip > seq) {
            return Shown::Gone;
        }
        self.keep(seq);
        self.want_root(seq);
        self.replica().root_at(seq).map_or(Shown::Coming, Shown::Is)
    }

    /// Whether a rebuilt link may stand at `seq`, as the replica's cap places one (`LiveReplay::may_hold_link`).
    fn may_hold_link(&self, seq: u64) -> bool {
        self.replica().may_hold_link(seq)
    }

    /// The cumulative command prefix the replica retains after `seq`; its link kept when the seq is not
    /// reached.
    fn link_at(&mut self, seq: u64) -> Shown {
        if let Some(link) = self.replica().link_at(seq) {
            // Judged again after the replica is far past it, the link must still be there.
            self.keep_link_present(seq);
            return Shown::Is(link.link);
        }
        if self.last_seq().is_some_and(|tip| tip >= seq) {
            return Shown::Gone;
        }
        self.keep(seq);
        Shown::Coming
    }
}
