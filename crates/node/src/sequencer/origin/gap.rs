//! A gap in a log: the commands a range published on chain holds and none of the log's other entries between them, as
//! `engine watch`'s copy and `engine replay` take them where the log lacks them. The commands are checked by their seals
//! and by the checkpoints after them; their `pq` seals, MACs and checkpoint entries are missing. A
//! checkpoint entry may stand at either edge of the gap, after the command before it or after its last: the command
//! after the edge then chains from the link that checkpoint restarts at, which its seq and state root give, and the
//! replay takes that link only when the command's seal verifies over it.

use anyhow::ensure;
use engine_core::eip712::B256;

use crate::log::CommandEntry;
use crate::log::command_seal::command_link;
use crate::sequencer::origin::Origin;

impl Origin {
    /// Takes the seqs `first` to `last` as a gap, the commands a range published on chain holds and nothing else of
    /// the log's (`Cover::gap`).
    pub(crate) fn gap(&mut self, first: u64, last: u64) {
        self.cover.gap(first, last);
    }

    /// Forgets the gaps past `tip`, the log's last command, and ends there one that holds it (`Cover::forget_gaps_after`).
    pub(crate) fn forget_gaps_after(&mut self, tip: Option<u64>) {
        self.cover.forget_gaps_after(tip);
    }

    /// Notes a gap's edge after the command at `seq`: the next command's seal may chain from `restart`, the link a
    /// checkpoint entry at `seq` restarts at, as one the log lacks with the gap would, rather than from that command's.
    pub(crate) fn gap_edge(&mut self, seq: u64, restart: B256) {
        self.edge = Some((seq, restart));
    }

    /// The seq of the checkpoint entry the log lacks that the last command's seal proved stood before it, once.
    pub(crate) fn take_restarted(&mut self) -> Option<u64> {
        self.restarted.take()
    }

    /// The link the command after a gap's edge chains from: the last command's when its seal verifies over it, else
    /// the edge's checkpoint link, where the chain then restarts as at a checkpoint entry.
    /// Error cases:
    /// - its seal verifies over neither
    pub(super) fn edge_link(&mut self, command: &CommandEntry, link: B256) -> anyhow::Result<B256> {
        let (Some((at, restart)), Some(seal)) = (self.edge.take(), command.seal.as_ref()) else { return Ok(link) };
        let seq = command.sequenced.seq;
        if seal.verify(seq, link).is_ok() {
            return Ok(link);
        }
        let restarted = command_link(restart, command)?;
        ensure!(
            seal.verify(seq, restarted).is_ok(),
            "the command at seq {seq} after the gap's edge at seq {at} carries a seal over neither the last command's \
             link nor a checkpoint's there"
        );
        // A checkpoint entry stood at `at`: the run before it ends there, and the chain restarts. The `pq` seal on the
        // command at `at`, which comes before that entry, is missing with it.
        self.seals.end_run()?;
        self.cover.gap(at, at);
        self.cover.checkpoint()?;
        self.restarted = Some(at);
        Ok(restarted)
    }
}
