//! The state a micro-step's unit reads: each read of the engine's committed keyed collections, with how it read, which
//! the witness a unit's proof needs follows from. An account's own parts are read through its key. The derived indexes
//! record nothing: a step rebuilds them from the accounts its witness lists (`classes`), and their upkeep within a
//! unit runs untracked (`Engine::untracked`). A read of a part with a leaf of its own is recorded even there
//! (`merkle::lodged`), since a witness's engine runs the same upkeep and needs the part.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::engine::Engine;
use crate::tracked::ReadLog;

/// How a read covered a collection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadMode {
    /// One key, present or not.
    Key,
    /// The entries in order, all or a range of them, or a group of them the state counts elsewhere (`key`).
    Iteration,
    /// How many entries there are, or whether there are none.
    Len,
    /// The entry with the least key.
    First,
    /// The entry with the greatest key.
    Last,
}

/// One read of a keyed collection of the state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Read {
    pub collection: &'static str,
    pub mode: ReadMode,
    /// The key a key read named, a walk's next member reached (`TrackedMap::next_after`) or the group a counted
    /// iteration covered (`TrackedMap::counted_range`), as JSON, or for a queue the place of the entry a read reached,
    /// which tells the unit's reads of the queue apart and is not the entry's leaf index.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The entries the read covered: one for a key, first or last, none for a length, every one for an iteration, and
    /// for a counted iteration the group's count.
    pub entries: u64,
}

/// The reads of one unit, collection by collection, each collection's in the order the unit made them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct UnitReads {
    pub reads: Vec<Read>,
}

impl UnitReads {
    /// The entries the unit read: for each collection, the most any one iteration of it covered, or else the distinct
    /// keys and places its reads and seeks named, and one for a first or last read that named none.
    pub fn entries(&self) -> u64 {
        let mut by_collection: BTreeMap<&str, (u64, BTreeSet<&str>)> = BTreeMap::new();
        for read in &self.reads {
            let (widest, keys) = by_collection.entry(read.collection).or_default();
            match read.mode {
                // A seek names the one entry it reached, counted with the keys.
                ReadMode::Iteration if read.key.is_some() => {
                    keys.insert(read.key.as_deref().expect("checked above"));
                }
                ReadMode::Iteration => *widest = (*widest).max(read.entries),
                ReadMode::Key | ReadMode::First | ReadMode::Last => {
                    keys.insert(read.key.as_deref().unwrap_or(match read.mode {
                        ReadMode::First => "first",
                        _ => "last",
                    }));
                }
                ReadMode::Len => {}
            }
        }
        by_collection.values().map(|(widest, keys)| (*widest).max(keys.len() as u64)).sum()
    }
}

impl Engine {
    /// Each keyed collection of the state, by name, with its read log.
    fn read_logs(&self) -> Vec<(&'static str, &ReadLog)> {
        let mut logs = vec![
            ("markets", self.markets.read_log()),
            ("accounts", self.accounts.read_log()),
            ("credited_refs", self.credited_refs.read_log()),
            ("staking_refs", self.staking_refs.read_log()),
            ("request_nonces", self.request_nonces.read_log()),
            ("request_buckets", self.request_buckets.read_log()),
            ("period_results", self.period_results.read_log()),
            ("entitlements", self.entitlements.read_log()),
            ("corporate_actions", self.corporate_actions.read_log()),
            ("corporate_refs", self.corporate_refs.read_log()),
            ("corporate_holdings", self.corporate_holdings.read_log()),
            ("emission_ledgers", self.emission_ledgers.read_log()),
            ("deposits", self.deposits.read_log()),
            ("deposit_transactions", self.deposit_transactions.read_log()),
            ("legacy_deposits", self.legacy_deposits.read_log()),
            ("reversed_deposits", self.reversed_deposits.read_log()),
            ("withdrawal_queue", self.withdrawal_queue.read_log()),
            ("withdrawal_approvals", self.withdrawal_approvals.read_log()),
            ("staked", self.staked.read_log()),
            ("distributions", self.distributions.read_log()),
            ("awards", self.awards.read_log()),
            ("session_keys", self.session_keys.read_log()),
            ("toxicity_scores", self.toxicity_scores.read_log()),
            ("markout_spreads", self.markout_spreads.read_log()),
            ("volumes", self.volumes.read_log()),
            ("sub_accounts", self.sub_accounts.read_log()),
            ("eligibility", self.eligibility.read_log()),
            ("held_deposits", self.held_deposits.read_log()),
            ("pending_deposits", self.pending_deposits.read_log()),
            ("markouts", self.markouts.read_log()),
            ("markups", self.operator_bounds.markups.read_log()),
            ("launch_bands", self.operator_bounds.launch_bands.read_log()),
            ("proposed_listings", self.operator_bounds.proposed_listings.read_log()),
        ];
        if let Some(notes) = &self.notes {
            logs.extend([("note_holdings", notes.holdings.read_log()), ("note_queue", notes.queue.read_log())]);
        }
        if let Some(custody) = &self.custody_indexes {
            let coverage = &custody.coverage;
            logs.extend([
                ("custody_pending", coverage.pending.read_log()),
                ("custody_holds", coverage.holds.read_log()),
                ("custody_above", coverage.above.read_log()),
                ("custody_by_id", coverage.by_id.read_log()),
                ("custody_missing", coverage.missing.read_log()),
                ("custody_unheld", coverage.unheld.read_log()),
                ("custody_legacy", custody.legacy.read_log()),
                ("custody_tickets", custody.tickets.read_log()),
            ]);
        }
        logs
    }

    /// Runs `upkeep`, the upkeep of a derived index, with no read recorded: a micro-step's proof rebuilds the derived
    /// indexes from the accounts it lists, so what keeping them reads is no read of the unit's. A read of a part with
    /// a leaf of its own still sets the part's flag, since a witness's engine runs the same upkeep and needs the part.
    pub(crate) fn untracked<R>(&mut self, upkeep: impl FnOnce(&mut Self) -> R) -> R {
        if !self.accounts.read_log().recording() {
            return upkeep(self);
        }
        self.read_logs().iter().for_each(|(_, log)| log.set_recording(false));
        let kept = upkeep(self);
        self.read_logs().iter().for_each(|(_, log)| log.set_recording(true));
        kept
    }

    /// Runs `read`, a check, with no read recorded. It is for reads of entries that a witness gives whole for another
    /// reason. An example is an account's pending markouts, which the witness gives whole once the unit reads the
    /// account's list of them. A read of a part with a leaf of its own still sets the part's flag.
    pub(crate) fn unrecorded<R>(&self, read: impl FnOnce() -> R) -> R {
        if !self.accounts.read_log().recording() {
            return read();
        }
        self.read_logs().iter().for_each(|(_, log)| log.set_recording(false));
        let kept = read();
        self.read_logs().iter().for_each(|(_, log)| log.set_recording(true));
        kept
    }

    /// Starts recording one unit's reads of every keyed collection and of every part with a leaf of its own.
    pub(crate) fn start_reads(&mut self) {
        self.read_logs().iter().for_each(|(_, log)| log.start());
        self.probe_lodged();
    }

    /// Stops recording and returns the unit's reads, collection by collection, then the parts with leaves of their own
    /// that the unit read.
    pub(crate) fn take_reads(&mut self) -> UnitReads {
        let mut reads: Vec<Read> = self
            .read_logs()
            .iter()
            .flat_map(|(collection, log)| {
                log.take().into_iter().map(|(mode, key, entries)| Read { collection, mode, key, entries })
            })
            .collect();
        reads.extend(self.take_lodged_reads());
        UnitReads { reads }
    }
}
