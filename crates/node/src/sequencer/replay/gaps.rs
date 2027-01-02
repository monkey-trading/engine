//! The gaps a replay passes: spans of the log that hold the commands a range published on chain holds and none of the
//! log's other entries, as `engine watch`'s copy takes them where neither the operator's stream nor its archive served
//! them, and `engine replay` where the log it reads lacks them (`origin::gap`). Nothing a gap lacks is made up: its
//! commands are checked by their seals and by the checkpoints after them, and the replay names, by seq, what the gap
//! leaves unauthenticated.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, ensure};
use engine_core::Engine;
use engine_core::eip712::B256;
use engine_core::inputs::{InputCounter, InputSource};

use crate::availability::published::Published;
use crate::log::command_seal::checkpoint_link_of;
use crate::log::{LogEntry, Pairing};
use crate::sequencer::replay::Replay;

/// A gap the replay passed: its seqs, and what of the log's it found missing there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gap {
    pub first: u64,
    pub last: u64,
    /// The seqs at the gap's edges where a checkpoint entry the log lacks stood, as the next command's seal proved.
    pub checkpoints: Vec<u64>,
    /// How many withdrawals the gap's commands approved whose signed entries the log lacks.
    pub unsigned: usize,
}

impl std::fmt::Display for Gap {
    /// The seqs, and what the gap leaves unauthenticated.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "seqs {} to {} hold only the commands published on chain: the pq seals, MACs, signer, withdrawal and \
             checkpoint entries the log holds between them are missing, and unauthenticated",
            self.first, self.last
        )?;
        for seq in &self.checkpoints {
            write!(f, "; a checkpoint entry the log lacks stood at seq {seq}")?;
        }
        if self.unsigned > 0 {
            write!(f, "; {} approved withdrawals have no signed entry", self.unsigned)?;
        }
        Ok(())
    }
}

/// A checkpoint entry the log lacks that a gap's edge proved stood after the command at `seq`, with the replay's root,
/// cumulative command prefix, stamp and inputs digest there, which `engine replay --custody-config` holds to the vault's
/// record, and the input counters behind that digest, which a watcher judges the posting's counters on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Proved {
    pub seq: u64,
    pub root: B256,
    pub prefix: B256,
    pub stamp: u64,
    pub inputs: B256,
    pub counters: Counters,
}

/// The engine's input counters in the digest's order, each source it does not count at count and hash zero, as a
/// proof against the inputs digest names them.
pub type Counters = [InputCounter; InputSource::ALL.len()];

/// `engine`'s input counters, as `Counters` names them.
pub(crate) fn counters_of(engine: &Engine) -> Counters {
    let counters = engine.input_counters();
    InputSource::ALL.map(|source| counters.and_then(|counters| counters.get(source)).unwrap_or_default())
}

/// The gaps a replay knows of, by first seq, and the ranges published on chain it fills the log's missing commands
/// from (`fill_from`).
#[derive(Debug, Default)]
pub(super) struct Gaps {
    /// The gaps, by first seq.
    known: BTreeMap<u64, Gap>,
    /// The ranges the replay takes the log's missing commands from.
    ranges: Vec<Published>,
    /// The seq and root of the checkpoint entry a gap's edge may lack, before the next command shows whether one stood
    /// there (`note_gap_edge`).
    edge: Option<(u64, B256)>,
    /// Each checkpoint entry the log lacks that the next command's seal proved stood at a gap's edge, by seq.
    proved: BTreeMap<u64, Proved>,
    /// The seqs of those past the vault's anchor that no replacement has superseded: outstanding, as a checkpoint entry
    /// there would be (`Replay::recovery_work`), so a replacement may name one as its parent.
    outstanding: BTreeSet<u64>,
    /// The cumulative command prefix and stamp the vault's checkpoint store records for each checkpoint the log lacks,
    /// which the replay holds a proven checkpoint there to (`hold_to_records`).
    recorded: BTreeMap<u64, (B256, u64)>,
    /// The vault's checkpoint store's interval cap, from which a checkpoint over an earlier one may be a fallback link
    /// (`hold_to_cap`).
    max_interval: Option<u64>,
}

impl Gaps {
    /// The gap that holds the command at `seq`.
    fn holding(&mut self, seq: u64) -> Option<&mut Gap> {
        self.known.range_mut(..=seq).next_back().map(|(_, gap)| gap).filter(|gap| seq <= gap.last)
    }

    /// Returns whether a gap holds a command from `from` to `to`, both included. The log lacks the withdrawal entries of
    /// a gap's commands.
    pub(super) fn holds_between(&self, from: u64, to: u64) -> bool {
        // Gaps do not overlap. The last gap to start at or before `to` is therefore the last to end among those gaps.
        self.known.range(..=to).next_back().is_some_and(|(_, gap)| gap.last >= from)
    }

    /// Whether the command at `seq` is in a gap.
    pub(super) fn holds(&self, seq: u64) -> bool {
        self.known.range(..=seq).next_back().is_some_and(|(_, gap)| seq <= gap.last)
    }

    /// Whether a gap's edge stands between the commands at `seq - 1` and `seq`: `seq` opens a gap, or one closes before
    /// it.
    fn edge_before(&self, seq: u64) -> bool {
        // Gaps do not overlap, so one that ends at `seq - 1` is the last to start at or before it.
        self.known.contains_key(&seq)
            || seq.checked_sub(1).is_some_and(|before| {
                self.known.range(..=before).next_back().is_some_and(|(_, gap)| gap.last == before)
            })
    }

    /// Records that a checkpoint entry the log lacks stood after the command at `seq`, an edge of a gap.
    fn restarted(&mut self, seq: u64) {
        let gap = match self.holding(seq) {
            Some(gap) => Some(gap),
            None => self.known.get_mut(&(seq + 1)),
        };
        if let Some(gap) = gap {
            gap.checkpoints.push(seq);
        }
    }

    /// Records that the gap's command at `seq` approved `approved` withdrawals, whose signed entries the gap lacks.
    pub(super) fn unsigned(&mut self, seq: u64, approved: usize) {
        if let Some(gap) = self.holding(seq) {
            gap.unsigned += approved;
        }
    }

    /// The gaps, in order.
    pub(super) fn list(&self) -> Vec<Gap> {
        self.known.values().cloned().collect()
    }

    /// The checkpoint entries the log lacks that the gaps' edges proved, in order.
    pub(super) fn proved(&self) -> Vec<Proved> {
        self.proved.values().copied().collect()
    }
}

impl Replay {
    /// Takes the seqs `first` to `last` as a gap in the log this replay reads, before it reads them.
    pub(crate) fn add_gap(&mut self, first: u64, last: u64) {
        self.origin.gap(first, last);
        self.gaps.known.insert(first, Gap { first, last, checkpoints: Vec::new(), unsigned: 0 });
    }

    /// How this replay pairs a log directory's listings with its segments: one that takes commands from ranges
    /// published on chain (`fill_from`) reads past the listed segments the directory lacks between two it holds,
    /// whose commands it takes or refuses the log for (`fill_before`).
    pub(crate) fn pairing(&self) -> Pairing {
        if self.gaps.ranges.is_empty() { Pairing::Whole } else { Pairing::Withheld }
    }

    /// The first and last seq of the gap at whose edge the next command's seal proved that a checkpoint entry the log
    /// lacks stood at `seq` (`restarted`).
    pub(crate) fn gap_lacking_checkpoint(&self, seq: u64) -> Option<(u64, u64)> {
        self.gaps.known.values().find(|gap| gap.checkpoints.contains(&seq)).map(|gap| (gap.first, gap.last))
    }

    /// Forgets the gaps past `tip`, the last command the log holds, and ends there one that holds it: a gap a watcher's
    /// copy recorded and never took, or took only in part before it stopped.
    pub(crate) fn forget_gaps_after(&mut self, tip: Option<u64>) {
        self.origin.forget_gaps_after(tip);
        self.gaps.known.retain(|first, _| tip.is_some_and(|tip| *first <= tip));
        self.gaps.known.values_mut().for_each(|gap| gap.last = gap.last.min(tip.unwrap_or(gap.last)));
    }

    /// Has this replay take the commands of `ranges`, ranges published on chain, where the log it reads lacks them,
    /// each as a gap (`fill_before`): `engine replay` over a log whose operator served no one a range it was challenged
    /// for, and published it on chain.
    pub(crate) fn fill_from(&mut self, mut ranges: Vec<Published>) {
        ranges.sort_by_key(|range| range.first_seq);
        self.gaps.ranges = ranges;
    }

    /// Before the command at `seq`, which follows a command the log holds with seqs between them missing: takes the
    /// missing commands from the ranges published on chain (`fill_from`), each range's part a gap of its own, since a
    /// checkpoint entry may stand where one range ends and the next begins.
    /// Error cases:
    /// - no range holds a missing seq, or the replay refuses one of the commands
    pub(super) fn fill_before(&mut self, seq: u64) -> anyhow::Result<()> {
        let Some(last) = self.engine.last_seq().filter(|last| seq > last + 1 && !self.gaps.ranges.is_empty()) else {
            return Ok(());
        };
        let mut parts = Vec::new();
        let mut next = last + 1;
        while next < seq {
            let range = self.gaps.ranges.iter().find(|range| range.first_seq <= next && next <= range.last_seq());
            let range = range.with_context(|| {
                format!("the log lacks seqs {next} to {}, and no range published on chain holds seq {next}", seq - 1)
            })?;
            let end = range.last_seq().min(seq - 1);
            let from = usize::try_from(next - range.first_seq)?;
            let commands = range.entries[from..=usize::try_from(end - range.first_seq)?].to_vec();
            ensure!(commands.len() as u64 == end + 1 - next, "the range from seq {} is short", range.first_seq);
            parts.push((next, end, commands));
            next = end + 1;
        }
        for (first, end, commands) in parts {
            self.add_gap(first, end);
            for command in commands {
                self.apply(&LogEntry::Command(command))?;
            }
        }
        Ok(())
    }

    /// Before the command at `seq`, at a gap's edge, with no checkpoint entry applied after the command before it:
    /// notes the link such an entry, which the gap may lack, would restart the seal chain at (`Origin::gap_edge`).
    /// Error cases:
    /// - a root still due on the root thread differs from the log's, or the thread has stopped
    pub(super) fn note_gap_edge(&mut self, seq: u64) -> anyhow::Result<()> {
        let Some(at) = seq.checked_sub(1).filter(|_| self.gaps.edge_before(seq)) else { return Ok(()) };
        if self.engine.last_seq() != Some(at) || self.last_signed_checkpoint.as_ref().is_some_and(|cp| cp.seq == at) {
            return Ok(());
        }
        self.roots.take_back(&mut self.engine)?;
        let root = B256::from(self.engine.state_root());
        self.origin.gap_edge(at, checkpoint_link_of(at, root));
        self.gaps.edge = Some((at, root));
        Ok(())
    }

    /// After the next command's seal proved that a checkpoint entry the log lacks stood after the command at `at`, at
    /// the root the replay noted there (`note_gap_edge`): takes it as the log's checkpoint there for all but its entry.
    /// It is a prefix point, the checkpoint a later one may name as its parent and a typed payout may prove against,
    /// held to the vault's record at its seq where the replay has one (`set_authorities`).
    /// Error cases:
    /// - no root was noted at `at`, the replay is not at `at` (`proved_here`), or the vault's record there holds
    ///   another root
    pub(super) fn restarted_at(&mut self, at: u64) -> anyhow::Result<()> {
        let root = self.gaps.edge.take().filter(|(seq, _)| *seq == at).map(|(_, root)| root);
        let root = root.with_context(|| format!("no root was noted at the gap's edge at seq {at}"))?;
        let proved = self.proved_here(at, root)?;
        if let Some(authority) = self.authorities.get(&at) {
            let accepted: B256 = authority.root.parse().context("the vault's checkpoint root")?;
            ensure!(
                accepted == root,
                "the checkpoint the gap's edge proved at seq {at} has root {root}, and the vault's has {accepted}"
            );
        }
        self.matches_record(at)?;
        // A prefix point, as a checkpoint entry is.
        if self.range.as_ref().is_none_or(|range| range.start.is_none()) {
            self.points.checkpoint(at, self.command_prefix.into());
        }
        self.gaps.restarted(at);
        self.gaps.proved.insert(at, proved);
        self.payout_checkpoints.insert(at, root);
        if let Some(parent) = self.recovery_parent
            && (!parent.has_checkpoint || at > parent.seq)
        {
            self.recovery_parent = Some(crate::log::CheckpointParent { has_checkpoint: true, seq: at, root });
            self.gaps.outstanding.insert(at);
        }
        Ok(())
    }

    /// Names the anchor at `seq`, whose checkpoint entry a gap lacks where the replay ends with the gap at the anchor's
    /// `root`, on that gap, as a proven checkpoint is named, with the replay's prefix, stamp, inputs digest and input
    /// counters there.
    /// Error cases:
    /// - the replay is not at `seq` (`proved_here`)
    pub(crate) fn ended_at_anchor(&mut self, seq: u64, root: B256) -> anyhow::Result<()> {
        let proved = self.proved_here(seq, root)?;
        self.gaps.restarted(seq);
        self.gaps.proved.insert(seq, proved);
        Ok(())
    }

    /// The checkpoint the log lacks that stood after the command at `seq` at `root`: the replay's cumulative command
    /// prefix, stamp, inputs digest and input counters as the engine stands after that command.
    /// Error cases:
    /// - the replay is not at `seq`: it has applied no command, another before it, or one past it
    fn proved_here(&self, seq: u64, root: B256) -> anyhow::Result<Proved> {
        let at = self.engine.last_seq();
        ensure!(
            at == Some(seq),
            "the replay is at seq {at:?}, not at the checkpoint the gap's edge proved at seq {seq}"
        );
        Ok(Proved {
            seq,
            root,
            prefix: B256::from(self.command_prefix),
            stamp: u64::try_from(self.engine.now()).unwrap_or_default(),
            inputs: self.engine.inputs_digest(),
            counters: counters_of(&self.engine),
        })
    }

    /// Holds each checkpoint the log lacks at a seq of `recorded` to the cumulative command prefix and stamp the vault's
    /// checkpoint store records for it, as a checkpoint entry's v3 fields are held: a gap's commands then commit to the
    /// prefix the vault took, not only to its root.
    pub(crate) fn hold_to_records(&mut self, recorded: BTreeMap<u64, (B256, u64)>) {
        self.gaps.recorded = recorded;
    }

    /// Takes the vault's checkpoint store's interval cap: a checkpoint covering exactly it over an earlier outstanding
    /// one may be a link of the fallback chain beside the main chain (`checkpoints::chains`), which supersedes no
    /// proven checkpoint (`supersede_proved_after`).
    pub(crate) fn hold_to_cap(&mut self, max_interval: Option<u64>) {
        self.gaps.max_interval = max_interval;
    }

    /// Checks the replay at the command at `seq`, the last applied, against the vault's record of the checkpoint the log
    /// lacks there, if it has one (`hold_to_records`).
    /// Error cases:
    /// - the replay's cumulative command prefix or the command's stamp differs from the record's
    pub(crate) fn matches_record(&self, seq: u64) -> anyhow::Result<()> {
        let Some((prefix, stamp)) = self.gaps.recorded.get(&seq) else { return Ok(()) };
        let held = B256::from(self.command_prefix);
        ensure!(
            held == *prefix,
            "the checkpoint the log lacks at seq {seq} has prefix {prefix}, the replay's is {held}"
        );
        let now = u64::try_from(self.engine.now()).unwrap_or_default();
        ensure!(now == *stamp, "the checkpoint the log lacks at seq {seq} has stamp {stamp}, its command's is {now}");
        Ok(())
    }

    /// Whether the command at `seq` is in a gap, taken from a range published on chain.
    pub(crate) fn in_gap(&self, seq: u64) -> bool {
        self.gaps.holds(seq)
    }

    /// Whether `signed` is a checkpoint the log lacks that a gap's edge proved past the vault's anchor and no replacement
    /// has superseded, so a replacement may name it as its parent, as it may an outstanding checkpoint entry.
    pub(super) fn outstanding_proved(&self, signed: crate::log::CheckpointParent) -> bool {
        self.gaps.outstanding.contains(&signed.seq) && self.proved_checkpoint(signed.seq) == Some(signed.root)
    }

    /// Supersedes the proven checkpoints after `signed`, as a replacement at `seq` over the checkpoint there supersedes
    /// the outstanding checkpoint entries after it. One covering exactly the store's interval cap may be a fallback
    /// link (`hold_to_cap`), beside a main chain that goes on, and supersedes nothing.
    pub(super) fn supersede_proved_after(&mut self, signed: crate::log::CheckpointParent, seq: u64) {
        if self.gaps.max_interval.is_none_or(|max| signed.interval_to(seq) != Some(max)) {
            self.gaps.outstanding.retain(|at| *at <= signed.seq);
        }
    }

    /// The root of the checkpoint entry the log lacks at `seq` that a gap's edge proved stood there.
    pub(crate) fn proved_checkpoint(&self, seq: u64) -> Option<B256> {
        self.proved(seq).map(|proved| proved.root)
    }

    /// The checkpoint entry the log lacks at `seq` that a gap's edge proved stood there, with the replay's root,
    /// cumulative command prefix, stamp, inputs digest and input counters.
    pub(crate) fn proved(&self, seq: u64) -> Option<Proved> {
        self.gaps.proved.get(&seq).copied()
    }

    /// Takes the commands of the ranges that go on from the log's last command, after the log's end: an operator that
    /// withheld its last range, published it on chain and wrote nothing after it.
    /// Error cases:
    /// - the replay refuses one of the commands
    pub(crate) fn fill_after_end(&mut self) -> anyhow::Result<()> {
        loop {
            let Some(next) = self.engine.last_seq().map(|last| last + 1) else { return Ok(()) };
            let held = self.gaps.ranges.iter().find(|range| range.first_seq <= next && next <= range.last_seq());
            let Some(range) = held.cloned() else { return Ok(()) };
            let from = usize::try_from(next - range.first_seq)?;
            self.add_gap(next, range.last_seq());
            for command in range.entries.into_iter().skip(from) {
                self.apply(&LogEntry::Command(command))?;
            }
        }
    }
}
