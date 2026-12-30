//! This module ties a rebuild of the authenticated index to the log entries that recovery's read-only pass
//! authenticated.
//!
//! The read-only pass fingerprints every typed entry it replays. The rebuild's writing pass computes the same
//! fingerprint, and the generation is exposed only when the two agree. The catalog's descriptors separately bind
//! the raw bytes of the segments, including the prefix of the active file.
//!
//! This module does not replay the log. `sequencer::snapshots::paired_recovery` runs the read-only pass, and
//! `sequencer::history_rebuild` runs the writing pass.

use anyhow::{Context, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::log::{LogEntry, Offset, offset_of};

/// A fingerprint of the complete prefix that the read-only replay read. The fingerprint is only compared with
/// another one, and it is never an authority for a root.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct ReplayFingerprint {
    pub entries: u64,
    pub last: Option<Offset>,
    pub digest: [u8; 32],
}

/// Builds a `ReplayFingerprint`. It is updated in the same visit that strictly replays each entry, from the
/// entry's canonical typed bytes.
pub(crate) struct Fingerprinter {
    hash: Sha256,
    entries: u64,
    last: Option<Offset>,
}

impl Fingerprinter {
    /// Returns an empty fingerprinter, whose hash starts with its own domain tag.
    pub(crate) fn new() -> Self {
        let mut hash = Sha256::new();
        hash.update(b"engine.history.rebuild-prefix.v1");
        Self { hash, entries: 0, last: None }
    }

    /// Adds `entry` to the fingerprint. Every command, withdrawal and checkpoint is added, in the order of the log.
    /// Error cases:
    /// - the entry cannot be encoded
    /// - the entry's offset cannot be found
    /// - the entry count overflows
    pub(crate) fn observe(&mut self, entry: &LogEntry) -> anyhow::Result<()> {
        let bytes = serde_json::to_vec(entry).context("encoding rebuild prefix entry")?;
        let offset = offset_of(self.last, entry)?;
        self.entries = self.entries.checked_add(1).context("rebuild prefix entry count overflow")?;
        self.hash.update((bytes.len() as u64).to_be_bytes());
        self.hash.update(&bytes);
        self.last = Some(offset);
        Ok(())
    }

    /// Returns the fingerprint of the entries added. The fingerprint stores none of their events or log history.
    pub(crate) fn finish(self) -> ReplayFingerprint {
        ReplayFingerprint { entries: self.entries, last: self.last, digest: self.hash.finalize().into() }
    }
}

impl ReplayFingerprint {
    /// Checks that the writing pass, whose fingerprint is `rebuilt`, read the same full prefix. The rebuilt
    /// generation is exposed only after this check passes.
    /// Error cases:
    /// - a command, event, checkpoint, completion, order or prefix length changed between the two passes
    pub(crate) fn verify(&self, rebuilt: &Self) -> anyhow::Result<()> {
        ensure!(self == rebuilt, "authenticated log prefix changed during history rebuild");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use engine_core::Engine;
    use engine_core::command::{Command, Sequenced};
    use engine_core::types::AccountId;

    use crate::log::{Checkpoint, CheckpointDomain, CommandEntry};
    use crate::tee::EnclaveKey;

    #[test]
    fn writing_rebuild_must_match_commands_checkpoints_order_and_complete_prefix() {
        let key = EnclaveKey::test_key();
        let domain = CheckpointDomain { chain_id: 31337, vault: AccountId([0; 20]) };
        let mut engine = Engine::new();
        let first = Sequenced { seq: 0, ts: 0, cmd: Command::Tick };
        let events = engine.apply(&first).unwrap();
        let root = engine.state_root();
        let entries = vec![
            LogEntry::Command(CommandEntry { seal: None, sequenced: first, events: Some(events) }),
            LogEntry::Checkpoint(Checkpoint {
                seq: 0,
                root: format!("0x{}", hex::encode(root)),
                signer: key.address_hex(),
                signature: key.sign_checkpoint(domain.chain_id, &domain.vault.0, 0, &root),
                domain: Some(domain),
                parent: None,
                pq_signature: None,
                deferred_withdrawals: false,
                v3: None,
            }),
            LogEntry::Command(CommandEntry {
                seal: None,
                sequenced: Sequenced { seq: 1, ts: 1, cmd: Command::Tick },
                events: Some(Vec::new()),
            }),
        ];
        let expected = fingerprint(&entries);
        expected.verify(&fingerprint(&entries)).unwrap();
        let mut changed = entries.clone();
        let LogEntry::Checkpoint(checkpoint) = &mut changed[1] else { unreachable!() };
        checkpoint.signature.push('0');
        assert!(
            expected.verify(&fingerprint(&changed)).is_err(),
            "unchanged final command cannot authorize changed checkpoint evidence"
        );
        let mut changed = entries.clone();
        let LogEntry::Command(command) = &mut changed[2] else { unreachable!() };
        command.sequenced.ts += 1;
        assert!(expected.verify(&fingerprint(&changed)).is_err());
        assert!(expected.verify(&fingerprint(&entries[..2])).is_err());
        let mut changed = entries;
        changed.swap(1, 2);
        assert!(expected.verify(&fingerprint(&changed)).is_err());
    }

    fn fingerprint(entries: &[LogEntry]) -> ReplayFingerprint {
        let mut fingerprint = Fingerprinter::new();
        for entry in entries {
            fingerprint.observe(entry).unwrap();
        }
        fingerprint.finish()
    }
}
