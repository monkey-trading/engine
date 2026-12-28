//! From `V121`, the counters the node's `InitInputCounters` starts and each mirrored command moves.
//!
//! A mirrored command of a counted source names the next index in its contract's count, or it is refused as
//! `MirroredInputRefused` and changes nothing, the counter included: a gap, a repeat, another order, or fields its
//! event's record cannot be rebuilt from. With the next index the counter moves over its record before the command's
//! own checks, so a command refused on its merits, which the contract emitted all the same, still consumes its event.
//! Three refusals consume nothing, since the event is still to come: a command the `V114` caps refuse, a repeat (a
//! chain reference already credited, or from `V92` a block at or below the carried frontier), and while a carried
//! genesis's stakes are mirrored again, a registry, schedule, vote or fault event, which waits for them (`remirror`).
//! A source the log does not count ignores the input a command names.
//!
//! The init names the finalised block the custody quorum read each count and hash at, and lines up with what the log
//! has consumed: the block is at or below the completed scan frontier and at or above the last mirrored event's block,
//! so the counts hold every event the log consumed and none it did not. While the carried stakes are mirrored again,
//! the staking count starts at zero, before any stake is mirrored again, and the held sources' counts are read at the
//! source's frontier they mirror to, past which their events count. The vault's count is the finalised custody
//! frontier's deposit count. No count can be `u64::MAX`, which would not advance.

use alloy_primitives::B256;

use crate::command::Command;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::inputs::{InputCounter, InputCountersInit, InputSource};
use crate::protocol::ProtocolVersion;

impl Engine {
    /// Moves the counter of the source of the event `cmd` mirrors over its record, if the log counts it; whether the
    /// command goes on to its own checks: false once it is refused as `MirroredInputRefused`.
    pub(crate) fn count_mirrored_input(&mut self, cmd: &Command, events: &mut Events) -> bool {
        let Some((source, input, chain_ref)) = cmd.mirrored_input() else { return true };
        let Some(counter) = self.input_counter(source) else { return true };
        let block = cmd.mirrored_block().expect("a mirrored command names its block");
        let repeat = self.staking_refs.contains(chain_ref) || self.carried_frontier_covering(block).is_some();
        if repeat || (source.held_by_remirror() && self.remirroring()) {
            // The command's own checks refuse it, and its event is still to come or already counted.
            return true;
        }
        let record = match (counter.count.checked_add(1), input) {
            (None, _) => Err(format!("the {source}'s count {} cannot advance", counter.count)),
            (Some(next), None) => Err(format!("the {source}'s event {next} is next, and the command names no index")),
            (Some(next), Some(input)) if input.index != next => {
                Err(format!("the {source}'s event {next} is next, not {}", input.index))
            }
            (Some(_), Some(input)) => cmd.input_record(input.time),
        };
        match record.map(|record| counter.chain(&record.as_record()).expect("the count advances")) {
            Ok(moved) => {
                self.input_counters.as_mut().expect("counted above").set(source, Some(moved));
                true
            }
            Err(reason) => {
                events.push(Event::MirroredInputRefused { source, chain_ref: chain_ref.to_owned(), reason });
                false
            }
        }
    }

    /// Records the counters the log starts from, once.
    /// Error cases:
    /// - before `V121`, or once recorded
    /// - a counter whose hash is zero while its count is not, or not while it is, or whose count is `u64::MAX`
    /// - with a staking, registry, schedule, vote or fault proof counter: staking not initialised, a zero block hash,
    ///   a block past the completed scan frontier, or while the carried stakes are mirrored again past the source's
    ///   frontier, another hash at that frontier's block, a block before the last mirrored event's, or with no
    ///   frontier completed a count other than zero
    /// - while the carried stakes are mirrored again, a staking counter other than zero, or one once a stake has been
    ///   mirrored again; or a registry, schedule, vote or fault proof counter read at another block than the source's
    ///   frontier
    /// - a vault counter whose count is not the finalised custody frontier's deposit count, or while a receipt above
    ///   that frontier carries no event its record can be rebuilt from (`check_receipt_event`)
    pub(crate) fn init_input_counters(&mut self, init: &InputCountersInit) -> Result<(), String> {
        if self.protocol_version < ProtocolVersion::V121 {
            return Err(format!("input counters need protocol {:?}", ProtocolVersion::V121));
        }
        if self.input_counters.is_some() {
            return Err("the input counters are already recorded".into());
        }
        let counters = &init.counters;
        let counted = |sources: &[InputSource]| sources.iter().filter_map(|source| counters.get(*source)).collect();
        let all: Vec<InputCounter> = counted(&InputSource::ALL);
        if all.iter().any(|counter| (counter.count == 0) != (counter.hash == B256::ZERO)) {
            return Err("a counter's hash is zero exactly while its count is".into());
        }
        if all.iter().any(|counter| counter.count == u64::MAX) {
            return Err(format!("a counter at {} cannot advance", u64::MAX));
        }
        let chain: Vec<InputCounter> = counted(&InputSource::ALL[1..]);
        if !chain.is_empty() {
            self.check_chain_counters_block(init, &chain)?;
        }
        if let Some(vault) = counters.vault {
            let count = self.custody_checkpoint.map_or(0, |checkpoint| checkpoint.deposit_count);
            if vault.count != count {
                return Err(format!("the vault's count {} is not the finalised deposit count {count}", vault.count));
            }
            self.check_receipts_above_frontier()?;
        }
        self.input_counters = Some(counters.clone());
        Ok(())
    }

    /// Checks the block the chain counters were read at against what the log has consumed.
    /// Error cases:
    /// - as `init_input_counters`, for a staking, registry, schedule, vote or fault proof counter
    fn check_chain_counters_block(&self, init: &InputCountersInit, chain: &[InputCounter]) -> Result<(), String> {
        let staking = self.staking.as_ref().ok_or("staking is not initialised")?;
        if init.block_hash == B256::ZERO {
            return Err("the counters' block hash is nonzero".into());
        }
        let counters = &init.counters;
        let staking_counter = counters.staking;
        let frontier = match staking.remirror {
            Some(pending) => {
                if staking_counter.is_some_and(|counter| counter != InputCounter::default()) {
                    return Err(
                        "the staking contract's count starts at zero while its stakes are mirrored again".into()
                    );
                }
                if staking_counter.is_some() && staking.mirrored_through.is_some() {
                    return Err(
                        "the staking contract's count cannot start at zero once a stake is mirrored again".into()
                    );
                }
                // The held sources' events wait for the re-mirror, and those it reaches through are repeats.
                let held =
                    InputSource::ALL.iter().any(|source| source.held_by_remirror() && counters.get(*source).is_some());
                if held && (init.block, init.block_hash) != (pending.through.block, pending.through.block_hash) {
                    return Err(format!(
                        "while the carried stakes are mirrored again, the counters are read at the source's frontier \
                         block {} {}",
                        pending.through.block, pending.through.block_hash
                    ));
                }
                Some(pending.through)
            }
            None => staking.completed_through,
        };
        let Some(frontier) = frontier else {
            if staking.mirrored_through.is_some() || chain.iter().any(|counter| counter.count != 0) {
                return Err("with no scan frontier completed, every chain count starts at zero".into());
            }
            return Ok(());
        };
        if init.block > frontier.block {
            return Err(format!("block {} is past the scan frontier at block {}", init.block, frontier.block));
        }
        if init.block == frontier.block && init.block_hash != frontier.block_hash {
            return Err(format!(
                "block {} is {}, not the scan frontier's {}",
                init.block, init.block_hash, frontier.block_hash
            ));
        }
        match staking.mirrored_through {
            Some(mirrored) if init.block < mirrored => {
                Err(format!("block {} is before the last mirrored event's block {mirrored}", init.block))
            }
            _ => Ok(()),
        }
    }
}
