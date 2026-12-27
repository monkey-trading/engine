//! A watcher's copy filled from chain where the operator served nothing: a range published on chain taken as the copy's
//! next commands, recorded as a gap the replica and every later start hold it to (`availability::gaps`). Only
//! `engine watch`'s follower fills a gap: a member's copy uploads the archive, hands over and is promoted, each of which
//! needs the operator's whole journal.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Context;
use engine_core::eip712::B256;
use engine_core::types::AccountId;
use tracing::warn;

use super::records::{Records, recording_from};
use crate::availability::gaps::GapLog;
use crate::availability::published::Published;
use crate::log::command_seal::checkpoint_link_of;
use crate::log::{CheckpointDomain, LogEntry, ReplayWorkers, offset_of};
use crate::sequencer::replay::LiveReplay;
use crate::standby::chain::Step;
use crate::standby::{Follower, ReplicaRefused};

impl Follower {
    /// `open_pinned`, with the replica holding the seqs `gaps` names, `first` to `last`, as gaps in the copy, the
    /// commands a range published on chain holds and none of the log's other entries, before it reads them.
    /// Error cases:
    /// - as `open_pinned`
    pub(crate) fn open_with_gaps(
        (dir, segment_commands, workers): (&Path, u64, ReplayWorkers),
        (domain, enclave, signers): (CheckpointDomain, AccountId, BTreeSet<AccountId>),
        records: Records,
        (posted, keep): (Option<(u64, B256)>, &[u64]),
        snapshot: Option<crate::daily_snapshots::Signed>,
        observe: impl FnMut(&LogEntry) -> anyhow::Result<()>,
        gaps: &[(u64, u64)],
    ) -> anyhow::Result<Self> {
        let fresh = || {
            let mut replica = LiveReplay::new(domain, signers.clone());
            keep.iter().for_each(|seq| replica.keep_rooted(*seq));
            gaps.iter().for_each(|(first, last)| replica.add_gap(*first, *last));
            recording_from(replica, &records, None)
        };
        let (copy, ids) = ((dir, segment_commands, workers), (domain, enclave, signers.clone()));
        Self::open_starting(copy, ids, fresh, &records, (posted, keep), snapshot, observe)
    }

    /// Has this follower fill the copy's gaps from chain (`fill`), keeping them in `log`, whose gaps the copy holds,
    /// as the replica opened with them (`open_with_gaps`) took them. A gap past the copy's last command, which a crash
    /// left recorded and untaken, is forgotten, and one that holds it ends there, for a later fill to go on with. The
    /// copy's chain goes on from the link the replica holds after them, and from a gap at the copy's end the next
    /// command may chain from the link a checkpoint entry the gap lacks would restart at.
    /// Error cases:
    /// - the gap file cannot be written
    pub(crate) fn fill_gaps_into(&mut self, mut log: GapLog) -> anyhow::Result<()> {
        let tip = self.replica.last_seq();
        log.forget_after(tip).context("forgetting the gaps the copy never took")?;
        self.replica.forget_gaps_after(tip);
        let spans = log.spans(tip);
        if !spans.is_empty() {
            self.copied.relink(self.replica.seal_link());
        }
        if let Some((_, last)) = spans.last()
            && tip == Some(*last)
        {
            self.copied.gap_edge(checkpoint_link_of(*last, self.replica.tip_root()));
        }
        self.gaps = Some(log);
        Ok(())
    }

    /// Takes `range`, a range published on chain, or the part of one a copy holding its earlier commands lacks, as the
    /// copy's next commands, where neither the operator's stream nor its archive gave them: only for a follower that
    /// fills gaps (`fill_gaps_into`), and only when the range starts right after the copy's last command. Every
    /// command must extend the copy's seal chain, the first from the link a checkpoint entry the copy lacks before the
    /// range would restart at if not from the last command's, before anything is written; then the gap is recorded,
    /// so a start that finds the commands holds them as a gap, and the replica takes each command before the copy
    /// does and the copy's link is told of it. Returns whether the copy took the range.
    /// Error cases:
    /// - the gap cannot be recorded
    /// - a command does not extend the copy (a `Rollback`)
    /// - the replica refuses a command (`ReplicaRefused`), or the copy cannot be written once the replica took one
    ///   (`OutOfStep`), after which the follower must be opened again
    pub(crate) fn fill(&mut self, range: &Published) -> anyhow::Result<bool> {
        let next = self.replica.last_seq().map_or(0, |seq| seq + 1);
        let Some(log) = self.gaps.as_mut().filter(|_| range.first_seq == next && !range.entries.is_empty()) else {
            return Ok(false);
        };
        // Every command must extend the copy before the gap is recorded or anything is written.
        let mut chain = self.copied.clone();
        chain.take_new();
        if let Some(before) = next.checked_sub(1) {
            chain.gap_edge(checkpoint_link_of(before, self.replica.tip_root()));
        }
        let mut taken = Vec::with_capacity(range.entries.len());
        for command in &range.entries {
            let entry = LogEntry::Command(command.clone());
            let offset = offset_of(chain.head(), &entry)?;
            let Step::Extends(link) = chain.check(offset, &entry)? else {
                unreachable!("a chain with no repeat pending takes only new entries")
            };
            chain.extend(offset, entry.clone(), link);
            taken.push((offset, entry));
        }
        log.record(range).context("recording the gap")?;
        let (first, last) = (range.first_seq, range.last_seq());
        self.replica.add_gap(first, last);
        let mut confirmed = None;
        for (offset, entry) in &taken {
            self.replica.apply(entry).map_err(|e| e.context(ReplicaRefused))?;
            self.writer.append(entry).context("appending a published command to the copy").context(OutOfStep)?;
            confirmed = self.note_taken(*offset, entry).or(confirmed);
        }
        self.writer.sync().context("syncing the copy").context(OutOfStep)?;
        self.note_durable(confirmed);
        chain.gap_edge(checkpoint_link_of(last, self.replica.tip_root()));
        self.copied = chain;
        warn!(
            first,
            last,
            checkpoint = range.origin.seq,
            "the copy took seqs {first} to {last} from the range published on chain, which neither the operator's \
             stream nor its archive gave: their pq seals, MACs, signer, withdrawal and checkpoint entries are missing, \
             and their commands are checked by their seals and by the checkpoints after them"
        );
        Ok(true)
    }
}

/// A fill that failed once the replica took some of its commands: the replica is ahead of the copy, and the follower
/// must be opened again from the copy.
#[derive(Debug)]
pub(crate) struct OutOfStep;

impl std::fmt::Display for OutOfStep {
    /// What the copy and its replica no longer agree on.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the copy's replica took commands published on chain that the copy did not keep")
    }
}

impl std::error::Error for OutOfStep {}

#[cfg(test)]
mod tests {
    use engine_core::eip712::B256;
    use engine_core::types::AccountId;

    use crate::availability::gaps::GapLog;
    use crate::availability::published::{Origin, Published};
    use crate::log::{CommandEntry, LogEntry, ReplayWorkers, offset_of};
    use crate::standby::Follower;
    use crate::standby::tests::{DOMAIN, copy_log, ticks};
    use crate::test_support::{cut_after_checkpoint, log_entries, scratch_dir};

    /// The commands of the log in `dir` from `first` through `last`, as a range published on chain holds them.
    fn published(dir: &std::path::Path, first: u64, last: u64) -> Published {
        let entries: Vec<CommandEntry> = log_entries(dir)
            .into_iter()
            .filter_map(|entry| match entry {
                LogEntry::Command(command) if (first..=last).contains(&command.sequenced.seq) => Some(command),
                _ => None,
            })
            .collect();
        let origin = Origin { seq: last, posted_at: 1, points: B256::repeat_byte(1) };
        Published { first_seq: first, entries, origin, challenge: 1 }
    }

    /// The checkpoints of the log in `dir`, by seq.
    fn checkpoints(dir: &std::path::Path) -> Vec<u64> {
        let held = log_entries(dir).into_iter().filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint.seq),
            _ => None,
        });
        held.collect()
    }

    /// The JSON lines of the log in `dir` from the first entry past seq `after`.
    fn lines_past(dir: &std::path::Path, after: u64) -> Vec<u8> {
        let (mut previous, mut lines) = (None, Vec::new());
        for entry in log_entries(dir) {
            let offset = offset_of(previous, &entry).unwrap();
            previous = Some(offset);
            if offset.seq > after {
                lines.extend(serde_json::to_vec(&entry).unwrap());
                lines.push(b'\n');
            }
        }
        lines
    }

    /// A copy of the log in `operator` cut after its checkpoint at `seq`, under `label`, and its follower.
    fn copy_through(operator: &std::path::Path, label: &str, seq: u64) -> (std::path::PathBuf, Follower) {
        let copy = scratch_dir(label);
        copy_log(operator, &copy);
        cut_after_checkpoint(&copy, seq);
        let signer = AccountId(crate::tee::EnclaveKey::test_key().address());
        (copy.clone(), Follower::open(&copy, 1024, DOMAIN, signer, [signer].into(), None, |_| {}).unwrap())
    }

    /// The copy in `copy` opened again with the gaps `spans`.
    fn reopen(copy: &std::path::Path, spans: &[(u64, u64)]) -> anyhow::Result<Follower> {
        let signer = AccountId(crate::tee::EnclaveKey::test_key().address());
        Follower::open_with_gaps(
            (copy, 1024, ReplayWorkers::available()),
            (DOMAIN, signer, [signer].into()),
            (None, None, None, None, Vec::new(), None),
            (None, &[]),
            None,
            |_| Ok(()),
            spans,
        )
    }

    /// A watcher's copy that stops at a checkpoint takes the range published on chain right after it, to the next
    /// checkpoint, records the gap, takes no range that does not start right after its last command, takes the
    /// operator's next command over the checkpoint entry the gap lacks, and opens again only with its gap.
    #[tokio::test]
    async fn a_watchers_copy_takes_the_next_published_range_and_opens_again_only_with_its_gap() {
        let operator = scratch_dir("gap-fill-operator");
        ticks(&operator, 12).await;
        let held = checkpoints(&operator);
        let (before, last) = (held[0], held[1]);
        let (copy, mut follower) = copy_through(&operator, "gap-fill-copy", before);
        let kept = scratch_dir("gap-fill-file");
        std::fs::create_dir_all(&kept).unwrap();
        let file = kept.join("gaps.json");
        let first = before + 1;
        assert!(!follower.fill(&published(&operator, first, last)).unwrap(), "no follower fills before it keeps gaps");
        follower.fill_gaps_into(GapLog::open(&file).unwrap()).unwrap();
        assert!(!follower.fill(&published(&operator, first + 1, last)).unwrap(), "only a range right after the copy");
        assert!(follower.fill(&published(&operator, first, last)).unwrap());
        assert_eq!(follower.tip().map(|(seq, _)| seq), Some(last));
        assert_eq!(GapLog::open(&file).unwrap().spans(Some(last)), [(first, last)]);
        // The operator's entries after the range, without the checkpoint entry at its end.
        let tip = follower.head().unwrap();
        follower.take_tail(tip, &lines_past(&operator, last)).expect("the next command chains from the checkpoint");
        let tip = follower.tip();
        drop(follower);
        assert!(reopen(&copy, &[]).is_err(), "the copy does not open without its gap");
        assert_eq!(reopen(&copy, &[(first, last)]).unwrap().tip(), tip, "the copy opens again through its gap");
    }

    /// A gap recorded past the copy's last command, as a crash before the copy took it leaves, is forgotten when the
    /// copy opens, so the stream may serve those seqs whole. A gap a crash cut short, after the copy took its first
    /// command, ends at that command when the copy opens again, and the copy takes the rest of the range from chain as
    /// a gap of its own, telling its link of each command, so a head seen ahead in the gap is checked.
    #[tokio::test]
    async fn a_copy_forgets_a_gap_it_never_took_and_takes_the_rest_of_one_cut_short() {
        let operator = scratch_dir("gap-rest-operator");
        ticks(&operator, 12).await;
        let held = checkpoints(&operator);
        let (before, last) = (held[0], held[1]);
        let kept = scratch_dir("gap-rest-file");
        std::fs::create_dir_all(&kept).unwrap();
        let file = kept.join("gaps.json");
        GapLog::open(&file).unwrap().record(&published(&operator, before + 1, last)).unwrap();
        let (copy, opened) = copy_through(&operator, "gap-rest-copy", before);
        drop(opened);
        let mut follower = reopen(&copy, &GapLog::open(&file).unwrap().spans(Some(u64::MAX))).unwrap();
        follower.fill_gaps_into(GapLog::open(&file).unwrap()).unwrap();
        assert!(GapLog::open(&file).unwrap().spans(Some(u64::MAX)).is_empty(), "the untaken gap is forgotten");
        // A fill recorded the range and wrote its first command before a crash.
        GapLog::open(&file).unwrap().record(&published(&operator, before + 1, last)).unwrap();
        let first = log_entries(&operator)
            .into_iter()
            .find(|entry| matches!(entry, LogEntry::Command(command) if command.sequenced.seq == before + 1));
        let mut line = serde_json::to_vec(&first.unwrap()).unwrap();
        line.push(b'\n');
        let head = follower.head().unwrap();
        follower.take_tail(head, &line).unwrap();
        drop(follower);
        let mut follower = reopen(&copy, &GapLog::open(&file).unwrap().spans(Some(u64::MAX))).unwrap();
        follower.fill_gaps_into(GapLog::open(&file).unwrap()).unwrap();
        let clipped = GapLog::open(&file).unwrap().spans(Some(u64::MAX));
        assert_eq!(clipped, [(before + 1, before + 1)], "the cut gap ends at the copy's last command");
        let link = crate::liveness::link::Copy::default();
        follower.link_with(link.clone());
        let conflicting = crate::log_heads::Head { seq: before + 2, link: B256::repeat_byte(9) };
        link.saw(1, conflicting);
        assert!(follower.fill(&published(&operator, before + 2, last)).unwrap(), "the copy takes the rest");
        assert_eq!(follower.tip().map(|(seq, _)| seq), Some(last));
        let spans = GapLog::open(&file).unwrap().spans(Some(last));
        assert_eq!(spans, [(before + 1, before + 1), (before + 2, last)], "the rest is a gap of its own");
        assert_eq!(link.conflicted(1), Some(before + 2), "the head in the gap is checked against the copy");
    }

    /// A copy whose replica requires the operator's `pq` seals, holding a command whose seal and checkpoint entry the
    /// operator withheld, takes the range after it: the range's first command proves the checkpoint at the gap's left
    /// edge, and the seal missing with it is excused.
    #[tokio::test]
    async fn a_copy_requiring_seals_takes_a_range_after_a_withheld_seal_and_checkpoint() {
        let operator = scratch_dir("gap-left-operator");
        ticks(&operator, 12).await;
        let held = checkpoints(&operator);
        let (before, at, last) = (held[0], held[1], held[2]);
        let copy = scratch_dir("gap-left-copy");
        copy_log(&operator, &copy);
        cut_after_checkpoint(&copy, before);
        let signer = AccountId(crate::tee::EnclaveKey::test_key().address());
        let expect = vec![(signer, crate::tee::EnclaveKey::test_key().pq_public_key().clone())];
        let mut follower = Follower::open_with_gaps(
            (&copy, 1024, ReplayWorkers::available()),
            (DOMAIN, signer, [signer].into()),
            (None, None, None, None, expect, None),
            (None, &[]),
            None,
            |_| Ok(()),
            &[],
        )
        .unwrap();
        let kept = scratch_dir("gap-left-file");
        std::fs::create_dir_all(&kept).unwrap();
        follower.fill_gaps_into(GapLog::open(&kept.join("gaps.json")).unwrap()).unwrap();
        // The stream serves the commands through `at` and the entries between them, but not those after `at`'s command.
        let (mut previous, mut served) = (None, Vec::new());
        for entry in log_entries(&operator) {
            let offset = offset_of(previous, &entry).unwrap();
            previous = Some(offset);
            if offset.seq > before && (offset.seq < at || (offset.seq == at && offset.index == 0)) {
                served.extend(serde_json::to_vec(&entry).unwrap());
                served.push(b'\n');
            }
        }
        let head = follower.head().unwrap();
        follower.take_tail(head, &served).unwrap();
        assert!(follower.fill(&published(&operator, at + 1, last)).unwrap(), "the copy takes the range");
        assert_eq!(follower.tip().map(|(seq, _)| seq), Some(last));
    }
}
