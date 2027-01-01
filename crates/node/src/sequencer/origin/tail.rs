//! Where a replay's read of a log ended, for the enclave's own recovery to require in that same read an end its keys
//! or an anchor outside the log authenticate (`log::journal::frontier::authenticate_end`): the frontier the start cut
//! the log to before the replay holds only for the bytes it read then, and the host may write the disk between.

use engine_core::eip712::B256;

use crate::log::{JournalMac, LogEntry, Offset, PqSeal};

/// The last entry a replay applied, as far as an authenticated end goes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Tail {
    /// Nothing applied: the log's start, or the checkpoint of the snapshot the replay went on from.
    #[default]
    Start,
    /// A journal MAC at `at`, the seal link before it being `link`.
    Mac { at: Offset, mac: JournalMac, link: B256 },
    /// A checkpoint, by seq and root as the log writes it.
    Checkpoint { seq: u64, root: String },
    /// A `pq` seal that followed the command it names with no command between, its seal link and cumulative prefix
    /// the replay's there (`Cover::seal`).
    Seal(PqSeal),
    /// Another signer's checkpoint an anchor names, or the `mac` line right after it (`frontier::AfterAnchor`). The
    /// checkpoint is an entry, or a rebuilt link that follows the command at its own seq with no command or checkpoint
    /// entry between them.
    AfterAnchor,
    /// Any other entry, or a seal another command separates from the one it names.
    Other,
}

impl Tail {
    /// The tail after `entry`, applied at `at` with the seal link `link` after it, the replay's last command being
    /// `last`.
    pub(super) fn after(entry: &LogEntry, at: Option<Offset>, link: B256, last: Option<u64>) -> Self {
        match (entry, at) {
            (LogEntry::Mac(mac), Some(at)) => Tail::Mac { at, mac: mac.clone(), link },
            (LogEntry::Checkpoint(checkpoint), _) => {
                Tail::Checkpoint { seq: checkpoint.seq, root: checkpoint.root.clone() }
            }
            (LogEntry::Pq(seal), _) if Some(seal.seq) == last => Tail::Seal(seal.clone()),
            _ => Tail::Other,
        }
    }
}
