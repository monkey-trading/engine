//! The runs of this enclave's own writes a read of the log stands in (`Run`), and the journal its own recovery's replay
//! holds the MACs in them to (`OwnJournal`).

use engine_core::eip712::B256;
use engine_core::types::AccountId;

use crate::log::{CheckpointDomain, JournalKey, JournalMac, LogEntry, Offset};

/// Whether `mac`, read at `at` after the seal link `link`, is under `key` in `domain`: over the lines its read found
/// before it, or over none (`B256::ZERO`), as the enclave makes one when it could not know them, which binds its place
/// and link alone (`Sequencer::mac_at`). A MAC whose lines its read could not know verifies only so.
pub(super) fn macs(key: &JournalKey, domain: CheckpointDomain, mac: &JournalMac, at: Offset, link: B256) -> bool {
    mac.lines.is_some_and(|lines| key.verifies(mac, domain, at, link, lines))
        || key.verifies(mac, domain, at, link, B256::ZERO)
}

/// This enclave's journal key, deployment and address, which its own recovery's replay holds the MACs in each run of
/// its writes to (`Run`), the ends the sealed keys name, from which it writes, and the checkpoints anchors name, after
/// which another signer's MAC stands at a read's end (`AfterAnchor`).
#[derive(Clone, Debug)]
pub(crate) struct OwnJournal {
    pub key: JournalKey,
    pub domain: CheckpointDomain,
    pub signer: AccountId,
    /// Ends of the log, by the offset of their last entry and the seal link after it (`Anchors::ends`).
    pub ends: Vec<(Offset, B256)>,
    /// Checkpoints an anchor names, by seq and root (`Anchors::checkpoints`).
    pub anchored: Vec<(u64, B256)>,
}

impl OwnJournal {
    /// Whether `mac`, read at `at` after the seal link `link`, is this enclave's (`macs`).
    pub(crate) fn macs(&self, mac: &JournalMac, at: Offset, link: B256) -> bool {
        macs(&self.key, self.domain, mac, at, link)
    }
}

/// Where a read of the log stands in this enclave's writes: in a run of them from a command it sealed, a checkpoint it
/// signed, a MAC of its own or an end the sealed keys name, to a command of another's; and the first `mac` line in such
/// a run that did not verify. The enclave ends every batch it writes with a MAC, so every MAC in its runs is its own,
/// and one that does not verify is the host's: a copy of a MAC line it put after lines of its own, from which the next
/// MAC binds the lines. A checkpoint's signer and signature stand outside the command prefix and the seal link, so no
/// seal binds them: a checkpoint naming this enclave starts a run, but one naming another ends none, and a host that
/// put another signer's name on a checkpoint the enclave wrote does not turn the MAC after it into one nobody checks.
/// Each signer's first entry after another's is a command, so only another signer's command, which the prefix and its
/// seals bind, ends a run.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Run {
    own: bool,
    broken: Option<Offset>,
}

impl Run {
    /// A run that `own` says stands in this enclave's writes, or not.
    pub(crate) fn starting(own: bool) -> Self {
        Self { own, broken: None }
    }

    /// Takes `entry`, read at `at`, in the runs of `signer`, `macs` saying whether a `mac` is its own. Returns whether
    /// it was a `mac` of its own (`Some(true)`), or one in its run that was not (`Some(false)`, the first noted).
    pub(crate) fn take(
        &mut self,
        entry: &LogEntry,
        at: Offset,
        signer: AccountId,
        macs: impl FnOnce(&JournalMac) -> bool,
    ) -> Option<bool> {
        match entry {
            LogEntry::Command(command) => self.own = command.seal.as_ref().is_some_and(|seal| seal.signer == signer),
            LogEntry::Checkpoint(checkpoint)
            | LogEntry::Link(crate::log::LinkEntry { work: crate::checkpoints::Work { checkpoint, .. }, .. }) => {
                self.own |= checkpoint.signer.parse::<AccountId>().is_ok_and(|by| by == signer);
            }
            LogEntry::Mac(mac) if macs(mac) => {
                self.own = true;
                return Some(true);
            }
            // A MAC whose lines the read could not know, at the start of a read whose segments before it hold none,
            // binds nothing the read can check, and breaks nothing.
            LogEntry::Mac(mac) if self.own && mac.lines.is_some() => {
                self.broken = self.broken.or(Some(at));
                return Some(false);
            }
            LogEntry::Mac(_) | LogEntry::Withdrawal(_) | LogEntry::Pq(_) | LogEntry::Signer(_) => {}
        }
        None
    }

    /// Notes an end the sealed keys name: this enclave writes from it.
    pub(crate) fn at_end(&mut self) {
        self.own = true;
    }

    /// The first `mac` line in a run of this enclave's writes that did not verify.
    pub(crate) fn broken(&self) -> Option<Offset> {
        self.broken
    }
}
