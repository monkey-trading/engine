//! A log of commands and checkpoint entries built in memory, as the sequencer writes one, for the availability
//! tests: its prefixes, the points the sequencer signs at each checkpoint, and a copy on disk.

use std::path::{Path, PathBuf};

use alloy::primitives::{Address, FixedBytes, U256};
use engine_core::command::{Command, Sequenced};
use engine_core::event::Event;
use engine_core::types::AccountId;

use super::*;
use crate::availability::LogSource;
use crate::availability::chain::Challenge;
use crate::log::points::root;
use crate::log::{Assignment, Checkpoint, CheckpointDomain, CommandEntry, SegmentedLog};
use crate::tee::EnclaveKey;
use crate::test_support::{published_manifest, scratch_dir};

/// A log built in memory: its entries and the prefix after each command.
#[derive(Default)]
pub(crate) struct Log {
    pub entries: Vec<(Offset, LogEntry)>,
    pub prefixes: Vec<B256>,
    pub v1: Vec<u64>,
}

impl Log {
    /// Appends commands at `seqs`, each carrying `padding` bytes in an event.
    pub(crate) fn commands(&mut self, seqs: std::ops::Range<u64>, padding: usize) {
        for seq in seqs {
            let command = command(seq, padding, self.v1.contains(&seq));
            let (bytes, chunked) = canonical_entry(&command).unwrap();
            let previous = self.prefixes.last().copied().unwrap_or(B256::ZERO);
            let identity = identity_of_bytes(&bytes, chunked);
            self.prefixes.push(B256::from(extend_command_prefix(previous.0, identity.digest)));
            self.entries.push((Offset::start_of(seq), LogEntry::Command(command)));
        }
    }

    /// Appends the checkpoint entry at `seq` over the checkpoint at `parent`, or none, and returns the entries so far.
    pub(crate) fn checkpoint(&mut self, seq: u64, parent: Option<u64>) -> Vec<(Offset, LogEntry)> {
        let (_, parent, v3) = self.target(seq, parent);
        let checkpoint = Checkpoint {
            parent: Some(parent),
            seq,
            root: format!("0x{}", hex::encode([seq as u8; 32])),
            signature: "0x".into(),
            pq_signature: None,
            signer: "0x".into(),
            domain: Some(domain()),
            deferred_withdrawals: false,
            v3: Some(v3),
        };
        self.entries.push((Offset { seq, index: 1 }, LogEntry::Checkpoint(checkpoint)));
        self.entries.clone()
    }

    /// Appends a rebuilt link at `seq` over the checkpoint at `parent`, after the commands so far, as the gate logs one.
    pub(crate) fn link(&mut self, seq: u64, parent: Option<u64>) {
        let (_, parent, v3) = self.target(seq, parent);
        let checkpoint = Checkpoint {
            parent: Some(parent),
            seq,
            root: format!("0x{}", hex::encode([seq as u8; 32])),
            signature: "0x".into(),
            pq_signature: None,
            signer: "0x".into(),
            domain: Some(domain()),
            deferred_withdrawals: true,
            v3: Some(v3),
        };
        let work = crate::checkpoints::Work::capture(checkpoint, Default::default(), &engine_core::Engine::new());
        let link = crate::log::LinkEntry::sign(work, &EnclaveKey::test_key()).unwrap();
        let last = self.entries.last().map(|(offset, _)| offset.next()).expect("a command before the link");
        self.entries.push((last, LogEntry::Link(link)));
    }

    /// The checkpoint at `seq` over `parent`, its v3 fields as the sequencer signs them: its points computed by a walk
    /// of the log as the sequencer counts it.
    pub(crate) fn target(&self, seq: u64, parent: Option<u64>) -> (u64, CheckpointParent, CheckpointV3) {
        let parent = CheckpointParent {
            has_checkpoint: parent.is_some(),
            seq: parent.unwrap_or(0),
            root: B256::from([parent.unwrap_or(0) as u8; 32]),
        };
        let mut points = Points::from_start();
        for (offset, entry) in &self.entries {
            match entry {
                LogEntry::Command(command) if command.sequenced.seq <= seq => {
                    let at = command.sequenced.seq;
                    let (bytes, chunked) = canonical_entry(command).unwrap();
                    points.command(at, self.prefix(at), identity_of_bytes(&bytes, chunked).len);
                }
                LogEntry::Checkpoint(checkpoint) if offset.seq < seq => {
                    points.checkpoint(checkpoint.seq, self.prefix(checkpoint.seq))
                }
                _ => {}
            }
        }
        let prefixes = &self.prefixes;
        let found = points.of(parent, seq, self.prefix(seq), |at| prefixes.get(at as usize).copied()).unwrap();
        let v3 = CheckpointV3 {
            prefix: self.prefix(seq),
            stamp: 1,
            inputs: B256::ZERO,
            epoch: 1,
            assignment: Assignment::default(),
            seal_link: B256::ZERO,
            points: root(&found),
        };
        (seq, parent, v3)
    }

    pub(crate) fn prefix(&self, seq: u64) -> B256 {
        self.prefixes[seq as usize]
    }

    /// Writes the log into `dir` and returns its manifest.
    pub(crate) fn write(&self, dir: &Path) -> watch::Receiver<Manifest> {
        std::fs::create_dir_all(dir).unwrap();
        let log = SegmentedLog::open(dir, |_| Ok(())).unwrap();
        let mut writer = log.into_writer(500, watch::channel(Default::default()).0).unwrap();
        for (_, entry) in &self.entries {
            writer.append(entry).unwrap();
        }
        writer.flush().unwrap();
        published_manifest(dir)
    }
}

/// The command at `seq`, sealed in the v1 format when `v1` and in the v2 one otherwise, with `padding` bytes of
/// rejection reason.
pub(crate) fn command(seq: u64, padding: usize, v1: bool) -> CommandEntry {
    let key = EnclaveKey::test_key();
    let link = B256::from([seq as u8; 32]);
    let events = if padding == 0 { Vec::new() } else { vec![Event::AdminRejected { reason: "x".repeat(padding) }] };
    let seal = if v1 { key.seal_command(domain(), link) } else { key.seal_command_v2(domain(), seq, 1, link) };
    CommandEntry {
        sequenced: Sequenced { seq, ts: 1_800_000_000_000 + seq as i64, cmd: Command::Tick },
        events: Some(events),
        seal: Some(seal),
    }
}

fn domain() -> CheckpointDomain {
    CheckpointDomain { chain_id: 31_337, vault: AccountId([0x11; 20]) }
}

/// A log on disk with a checkpoint at 1199 over none and one at 2499 over it, whose interval the responder tests
/// challenge: three ranges, from points 1199, 2199 and 2499.
pub(crate) struct OwnLog {
    pub dir: PathBuf,
    pub manifest: watch::Receiver<Manifest>,
    pub interval: Interval,
}

impl OwnLog {
    /// Writes the log into a scratch directory named `name`.
    pub(crate) fn write(name: &str) -> Self {
        let dir = scratch_dir(name);
        let mut log = Log::default();
        log.commands(0..1200, 0);
        log.checkpoint(1199, None);
        log.commands(1200..2500, 0);
        log.checkpoint(2499, Some(1199));
        log.commands(2500..2510, 0);
        let manifest = log.write(&dir);
        let interval = interval(&dir, &manifest, 2499, None).unwrap().unwrap();
        Self { dir, manifest, interval }
    }

    /// The log, as the poster's.
    pub(crate) fn source(&self) -> LogSource {
        LogSource::poster(self.dir.clone(), self.manifest.clone())
    }

    /// The log, as a copy's.
    pub(crate) fn copy(&self) -> LogSource {
        LogSource::copy(self.dir.clone(), self.manifest.clone())
    }

    /// An open challenge of range `index` of the checkpoint at 2499, due at 1,007,200.
    pub(crate) fn challenge(&self, index: u32) -> Challenge {
        Challenge {
            challenger: Address::repeat_byte(0xcc),
            seq: 2499,
            index,
            dueAt: 1_007_200,
            postedAt: 999_000,
            epoch: 1,
            position: 0,
            status: 1,
            bounded: false,
            command: false,
            turn: 0,
            firstSeq: 0,
            endSeq: 0,
            bond: U256::from(1),
            points: FixedBytes::from(self.interval.v3.points.0),
            startPrefix: FixedBytes::ZERO,
            endPrefix: FixedBytes::ZERO,
        }
    }

    /// Range `index`'s entries.
    pub(crate) fn range(&self, index: usize) -> Vec<RangeEntry> {
        entries_of(&self.dir, &self.manifest, &self.interval, index).unwrap()
    }

    /// Range `index`'s entries' bytes.
    pub(crate) fn entries(&self, index: usize) -> Vec<Vec<u8>> {
        self.range(index).into_iter().map(|entry| entry.bytes).collect()
    }
}
