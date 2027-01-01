//! The journal MAC another signer ended its batch with, right after a checkpoint an anchor names: a standby's takeover
//! cuts its copy back to the vault's checkpoint and keeps the MAC after it (`keys::cut_to_finalized_anchor`), as every
//! follower's copy of the outgoing operator's log holds it, so the new key's first start keeps it too and its log and
//! those copies agree. A cut to a rebuilt link ends the copy at the link, which follows the command at its own seq
//! with no command or checkpoint entry between them.

use engine_core::eip712::B256;
use engine_core::types::AccountId;

use crate::log::{LogEntry, Offset};

/// Where a read of the log stands after another signer's checkpoint an anchor names: the line it may end at there, that
/// checkpoint or the `mac` line right after it. A rebuilt link stands as that checkpoint where it follows the command at
/// its own seq with no command or checkpoint entry between them. One the gate logged after later commands does not.
/// This enclave's own checkpoints count for nothing here, since its MACs end its runs.
#[derive(Clone, Debug, Default)]
pub(crate) struct AfterAnchor {
    /// The last such line read.
    end: Option<Offset>,
    /// Whether the last line read was such a checkpoint.
    at_checkpoint: bool,
    /// The seq of the last command read, while no checkpoint entry follows it.
    tip: Option<u64>,
}

impl AfterAnchor {
    /// Takes `entry`, read at `at`, against the checkpoints `anchored` names, by seq and root, `own` being this
    /// enclave's signer.
    pub(crate) fn take(&mut self, entry: &LogEntry, at: Offset, anchored: &[(u64, B256)], own: AccountId) {
        let at_checkpoint = std::mem::take(&mut self.at_checkpoint);
        let named = |checkpoint: &crate::log::Checkpoint| {
            let signer = checkpoint.signer.parse::<AccountId>().ok();
            let root = checkpoint.root.parse::<B256>().ok();
            signer.is_some_and(|signer| signer != own)
                && root.is_some_and(|root| anchored.contains(&(checkpoint.seq, root)))
        };
        match entry {
            LogEntry::Command(command) => self.tip = Some(command.sequenced.seq),
            LogEntry::Checkpoint(checkpoint) => {
                self.tip = None;
                if named(checkpoint) {
                    (self.end, self.at_checkpoint) = (Some(at), true);
                }
            }
            LogEntry::Link(link) if self.tip == Some(link.work.checkpoint.seq) && named(&link.work.checkpoint) => {
                (self.end, self.at_checkpoint) = (Some(at), true);
            }
            LogEntry::Mac(_) if at_checkpoint => self.end = Some(at),
            LogEntry::Mac(_) | LogEntry::Withdrawal(_) | LogEntry::Pq(_) | LogEntry::Signer(_) | LogEntry::Link(_) => {}
        }
    }

    /// The last line a read may end at after another signer's anchored checkpoint, if it took one.
    pub(crate) fn end(&self) -> Option<Offset> {
        self.end
    }
}
