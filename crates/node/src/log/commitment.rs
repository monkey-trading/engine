//! Commitments bind a derived history head to the exact authenticated command/event prefix. A command sealed in
//! the v2 seal format hashes into the prefix in 64 KiB chunks (`engine.log.command.v2`), so a contract can rehash
//! an entry larger than a transaction with the SHA-256 precompile, one chunk a call; an older command hashes whole
//! (`engine.log.command.v1`).

use anyhow::Context;
use engine_core::eip712::B256;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Write};

use crate::log::CommandEntry;

/// The bytes of a v2 command's canonical encoding each SHA-256 call of its digest takes: 64 KiB.
pub(crate) const COMMAND_CHUNK: usize = 65_536;

/// A command's identity in the cumulative command prefix and the length of the canonical bytes it hashes,
/// which the prefix points count (`checkpoints::points`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    pub digest: [u8; 32],
    pub len: u64,
}

/// Commits to the canonical typed command, its complete logged event vector and its seal, the seal
/// spelt as its writer spells it (`CommandSeal::respelt`): every copy of one history commits alike,
/// and the writer's own entries commit to the bytes it wrote. A command with a v2 seal hashes in chunks.
/// Error cases:
/// - canonical command encoding fails, or the seal's signature is not 65 bytes of hex
pub(crate) fn command_digest(command: &CommandEntry) -> anyhow::Result<[u8; 32]> {
    Ok(command_identity(command)?.digest)
}

/// `command_digest`, with the length of the bytes it hashed.
/// Error cases:
/// - as `command_digest`
pub(crate) fn command_identity(command: &CommandEntry) -> anyhow::Result<Identity> {
    let chunked = command.seal.as_ref().is_some_and(|seal| seal.is_v2());
    match command.seal.as_ref().map(|seal| seal.respelt()).transpose()?.flatten() {
        Some(seal) => identity_of(&CommandEntry { seal: Some(seal), ..command.clone() }, chunked),
        None => identity_of(command, chunked),
    }
}

/// The canonical bytes of `command` that its identity hashes, the seal spelt as its writer spells it, and whether they
/// hash in chunks (a v2 seal): what an availability publication carries for the command.
/// Error cases:
/// - as `command_digest`
pub(crate) fn canonical_entry(command: &CommandEntry) -> anyhow::Result<(Vec<u8>, bool)> {
    let chunked = command.seal.as_ref().is_some_and(|seal| seal.is_v2());
    let bytes = match command.seal.as_ref().map(|seal| seal.respelt()).transpose()?.flatten() {
        Some(seal) => serde_json::to_vec(&CommandEntry { seal: Some(seal), ..command.clone() }),
        None => serde_json::to_vec(command),
    }
    .context("encoding the canonical command entry")?;
    Ok((bytes, chunked))
}

/// The identity of `bytes`, a command's canonical entry, hashed in chunks when `chunked`, as `identity_of` hashes the
/// entry it encodes.
pub(crate) fn identity_of_bytes(bytes: &[u8], chunked: bool) -> Identity {
    let mut writer = HashWriter::new(chunked);
    writer.write_all(bytes).expect("hashing writes nothing that can fail");
    Identity { digest: writer.hash.finalize().into(), len: writer.len }
}

/// Whether `a` and `b` are the same command, as the command prefix reads them: one whose seal a copy
/// spells otherwise is its writer's. A command whose identity cannot be computed is no other's.
pub(crate) fn same_command(a: &CommandEntry, b: &CommandEntry) -> bool {
    a == b || matches!((command_digest(a), command_digest(b)), (Ok(a), Ok(b)) if a == b)
}

/// The command identity over `entry`, a command entry as it serializes, whose canonical bytes stream
/// into the hash: whole under `engine.log.command.v1`, or, `chunked`, as v2 chains them: the first
/// `COMMAND_CHUNK` bytes hashed after `engine.log.command.v2`, and each later chunk after the hash before it.
/// Error cases:
/// - canonical command encoding fails
pub(crate) fn identity_of(entry: &impl Serialize, chunked: bool) -> anyhow::Result<Identity> {
    let mut writer = HashWriter::new(chunked);
    serde_json::to_writer(&mut writer, entry).context("encoding authenticated command identity")?;
    Ok(Identity { digest: writer.hash.finalize().into(), len: writer.len })
}

/// Feeds serde's canonical bytes directly into SHA-256, chaining a fresh hash every `COMMAND_CHUNK` bytes when
/// chunked.
struct HashWriter {
    hash: Sha256,
    chunked: bool,
    /// The bytes written so far, and those in the open chunk.
    len: u64,
    in_chunk: usize,
}

impl HashWriter {
    /// A writer over nothing yet, its first hash begun with the domain.
    fn new(chunked: bool) -> Self {
        let mut hash = Sha256::new();
        hash.update(if chunked { &b"engine.log.command.v2"[..] } else { &b"engine.log.command.v1"[..] });
        Self { hash, chunked, len: 0, in_chunk: 0 }
    }
}

impl Write for HashWriter {
    /// Hashes `bytes`, chaining past each full chunk.
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        let written = bytes.len();
        self.len += written as u64;
        if !self.chunked {
            self.hash.update(bytes);
            return Ok(written);
        }
        while !bytes.is_empty() {
            if self.in_chunk == COMMAND_CHUNK {
                let previous: [u8; 32] = std::mem::take(&mut self.hash).finalize().into();
                self.hash.update(previous);
                self.in_chunk = 0;
            }
            let take = bytes.len().min(COMMAND_CHUNK - self.in_chunk);
            self.hash.update(&bytes[..take]);
            self.in_chunk += take;
            bytes = &bytes[take..];
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Extends a command-prefix commitment with one fixed-length command identity.
pub(crate) fn extend_command_prefix(previous: [u8; 32], command: [u8; 32]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"engine.log.command-prefix.v1");
    hash.update(previous);
    hash.update(command);
    hash.finalize().into()
}

/// The highest-seq `PrefixRing::CAPACITY` (seq, cumulative-prefix) pairs recorded from one log:
/// evidence that the log holds an on-chain head. A head at a retained seq naming another prefix is
/// foreign to the log; one at a seq the ring does not hold carries no evidence either way.
#[derive(Debug, Clone)]
pub(crate) struct PrefixRing {
    pairs: BTreeMap<u64, B256>,
    capacity: usize,
}

impl Default for PrefixRing {
    /// An empty ring of `CAPACITY` pairs.
    fn default() -> Self {
        Self::with_capacity(Self::CAPACITY)
    }
}

impl PrefixRing {
    /// How many pairs the ring retains: the latest commands' as many as a follower's replica keeps
    /// links for (`RETAINED_LINKS`), so a restart that replays the log and a start from a replica
    /// seed the sequencer's tip ring and the log-head poster alike (2,048 in tests, so a test can
    /// lag past it). A head at a seq the ring no longer holds carries no evidence: the log-head
    /// poster does not adopt it, and a restart checks whatever the chain holds against the whole log.
    pub(crate) const CAPACITY: usize = if cfg!(test) { 2_048 } else { Self::RELEASE_CAPACITY };
    /// `CAPACITY` in a build that is not a test's.
    pub(crate) const RELEASE_CAPACITY: usize = 1 << 16;

    /// An empty ring retaining `capacity` pairs.
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self { pairs: BTreeMap::new(), capacity }
    }

    /// Records the cumulative prefix after `seq`, evicting the lowest seq past the capacity.
    pub(crate) fn record(&mut self, seq: u64, prefix: B256) {
        self.pairs.insert(seq, prefix);
        if self.pairs.len() > self.capacity {
            self.pairs.pop_first();
        }
    }

    /// Records every pair `other` retains.
    pub(crate) fn extend(&mut self, other: &PrefixRing) {
        other.pairs.iter().for_each(|(seq, prefix)| self.record(*seq, *prefix));
    }

    /// The retained cumulative prefix after `seq`, if the ring holds it.
    pub(crate) fn prefix_at(&self, seq: u64) -> Option<B256> {
        self.pairs.get(&seq).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::command::{Command, Sequenced};
    use engine_core::event::Event;
    use engine_core::types::AccountId;

    #[test]
    fn the_ring_retains_the_prefix_at_a_recorded_seq() {
        let mut ring = PrefixRing::default();
        assert_eq!(ring.prefix_at(7), None);
        ring.record(7, B256::from([7; 32]));
        assert_eq!(ring.prefix_at(7), Some(B256::from([7; 32])));
        assert_eq!(ring.prefix_at(8), None, "only recorded seqs carry evidence");
        ring.record(7, B256::from([8; 32]));
        assert_eq!(ring.prefix_at(7), Some(B256::from([8; 32])), "re-recording replaces the pair");
    }

    #[test]
    fn the_ring_evicts_the_lowest_seqs_past_the_capacity() {
        let mut ring = PrefixRing::default();
        for seq in 0..PrefixRing::CAPACITY as u64 + 4 {
            ring.record(seq, B256::from([1; 32]));
        }
        assert_eq!(ring.prefix_at(0), None, "the lowest seqs evict");
        assert_eq!(ring.prefix_at(3), None);
        assert_eq!(ring.prefix_at(4), Some(B256::from([1; 32])));
        assert!(ring.prefix_at(PrefixRing::CAPACITY as u64 + 3).is_some(), "the highest seqs are retained");
    }

    #[test]
    fn streaming_identity_preserves_canonical_bytes_and_covers_all_logged_events() {
        let mut command = CommandEntry {
            seal: None,
            sequenced: Sequenced { seq: 0, ts: 0, cmd: Command::Tick },
            events: Some(Vec::new()),
        };
        let mut expected = Sha256::new();
        expected.update(b"engine.log.command.v1");
        expected.update(serde_json::to_vec(&command).unwrap());
        assert_eq!(command_digest(&command).unwrap(), <[u8; 32]>::from(expected.finalize()));
        let previous = command_digest(&command).unwrap();
        command
            .events
            .as_mut()
            .unwrap()
            .push(Event::Deposited { account: AccountId([1; 20]), amount: engine_core::Fixed::ONE });
        let changed = command_digest(&command).unwrap();
        assert_ne!(previous, changed);
        assert_ne!(extend_command_prefix([0; 32], previous), extend_command_prefix([0; 32], changed));
        assert_ne!(extend_command_prefix([0; 32], changed), extend_command_prefix(previous, changed));
    }

    /// A command whose seal a copy spells in upper case is its writer's, as the history index's progress
    /// check and the command prefix read it; another command is not.
    #[test]
    fn a_command_spelt_otherwise_is_the_same_command() {
        let key = crate::tee::EnclaveKey::test_key();
        let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };
        let command = |seq: u64| {
            let mut command = CommandEntry {
                seal: None,
                sequenced: Sequenced { seq, ts: 0, cmd: Command::Tick },
                events: Some(Vec::new()),
            };
            command.seal = Some(key.seal_command(domain, B256::from([seq as u8; 32])));
            command
        };
        let mut respelt = command(1);
        let seal = respelt.seal.as_mut().unwrap();
        seal.signature = format!("0x{}", seal.signature.trim_start_matches("0x").to_uppercase());
        assert_ne!(respelt, command(1), "the copy spells the seal as its writer does");
        assert!(same_command(&respelt, &command(1)), "a respelt seal makes another command");
        assert!(!same_command(&command(2), &command(1)), "another command is the same");
    }

    /// A command's canonical entry hashes to its identity, chunked for a v2 seal and whole for a v1 one, and its seal
    /// is spelt as its writer spells it, so a copy that spells it otherwise publishes the writer's bytes.
    #[test]
    fn a_canonical_entry_hashes_to_the_commands_identity() {
        let key = crate::tee::EnclaveKey::test_key();
        let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };
        for v2 in [false, true] {
            let mut command = CommandEntry {
                seal: None,
                sequenced: Sequenced { seq: 4, ts: 9, cmd: Command::Tick },
                events: Some(vec![Event::AdminRejected { reason: "y".repeat(2 * COMMAND_CHUNK) }]),
            };
            let link = B256::from([4; 32]);
            command.seal =
                Some(if v2 { key.seal_command_v2(domain, 4, 1, link) } else { key.seal_command(domain, link) });
            let (bytes, chunked) = canonical_entry(&command).unwrap();
            assert_eq!(chunked, v2);
            assert_eq!(identity_of_bytes(&bytes, chunked), command_identity(&command).unwrap());
            let mut respelt = command.clone();
            let seal = respelt.seal.as_mut().unwrap();
            seal.signature = format!("0x{}", seal.signature.trim_start_matches("0x").to_uppercase());
            assert_eq!(canonical_entry(&respelt).unwrap().0, bytes, "the writer's spelling");
        }
    }

    /// A command with a v2 seal hashes as `engine.log.command.v2` chains its 64 KiB chunks: one hash for an
    /// entry of exactly one chunk, two from one byte more, three past two chunks; a v1 seal of the same command
    /// hashes whole under v1's tag, and each identity counts every byte of the entry.
    #[test]
    fn a_v2_command_hashes_in_chained_chunks() {
        let key = crate::tee::EnclaveKey::test_key();
        let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };
        let entry = |reason: String, v2: bool| {
            let mut command = CommandEntry {
                seal: None,
                sequenced: Sequenced { seq: 9, ts: 0, cmd: Command::Tick },
                events: Some(vec![Event::AdminRejected { reason }]),
            };
            let link = B256::from([9; 32]);
            command.seal =
                Some(if v2 { key.seal_command_v2(domain, 9, 1, link) } else { key.seal_command(domain, link) });
            command
        };
        let chained = |bytes: &[u8]| {
            let mut chunks = bytes.chunks(COMMAND_CHUNK);
            let mut hash: [u8; 32] = Sha256::new()
                .chain_update(b"engine.log.command.v2")
                .chain_update(chunks.next().unwrap())
                .finalize()
                .into();
            for chunk in chunks {
                hash = Sha256::new().chain_update(hash).chain_update(chunk).finalize().into();
            }
            hash
        };
        let base = serde_json::to_vec(&entry(String::new(), true)).unwrap().len();
        for (extra, hashes) in [(0, 1), (1, 2), (COMMAND_CHUNK + 1, 3)] {
            let command = entry("x".repeat(COMMAND_CHUNK - base + extra), true);
            let bytes = serde_json::to_vec(&command).unwrap();
            assert_eq!(bytes.len(), COMMAND_CHUNK + extra);
            assert_eq!(bytes.chunks(COMMAND_CHUNK).count(), hashes);
            let identity = command_identity(&command).unwrap();
            assert_eq!(identity, Identity { digest: chained(&bytes), len: bytes.len() as u64 });
            assert_eq!(command_digest(&command).unwrap(), identity.digest);
        }
        let v1 = entry("x".repeat(3 * COMMAND_CHUNK), false);
        let bytes = serde_json::to_vec(&v1).unwrap();
        let whole: [u8; 32] =
            Sha256::new().chain_update(b"engine.log.command.v1").chain_update(&bytes).finalize().into();
        assert_eq!(command_identity(&v1).unwrap(), Identity { digest: whole, len: bytes.len() as u64 });
    }
}
