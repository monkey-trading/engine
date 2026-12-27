//! What the copy tells its link of each entry it takes, from a tail, the archive or a range published on chain: the
//! entry, each command's link, and the head a page confirms once the entries are durable.

use engine_core::types::AccountId;

use crate::log::{LogEntry, Offset};
use crate::log_heads::Head;
use crate::standby::Follower;

impl Follower {
    /// Tells the copy's link of `entry`, which the copy took at `offset` once its replica applied it, and returns the
    /// head it confirms, if any; with no link, the entries the copy held when it was opened are dropped
    /// (`forget_opened`).
    pub(super) fn note_taken(&mut self, offset: Offset, entry: &LogEntry) -> Option<(Head, Option<AccountId>)> {
        let Some(link) = &self.link else {
            self.forget_opened();
            return None;
        };
        link.appended(offset, entry);
        if let LogEntry::Command(command) = entry {
            let sealer = command.seal.as_ref().map(|seal| seal.signer);
            link.linked(command.sequenced.seq, self.replica.head_link(), sealer);
        }
        // A page confirms what the stream does (`final_head`).
        crate::standby::follow::final_head(&self.replica, entry)
    }

    /// Tells the copy's link that `last`, the last head the entries just synced confirm, is durable.
    pub(super) fn note_durable(&self, last: Option<(Head, Option<AccountId>)>) {
        if let (Some(link), Some((head, sealer))) = (&self.link, last) {
            link.durable(head, sealer);
        }
    }
}
