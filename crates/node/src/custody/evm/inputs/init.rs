//! The deposit watcher's `InitInputCounters`. The chain counters are read through the quorum where the log's consumed
//! events line up with a block: on a log that has consumed no staking event and completed no frontier, every count
//! from zero, once a read at the block before the staking scan's start shows the contracts had emitted nothing by
//! then, so every window is checked complete; while a carried genesis's stakes are mirrored again, before the first
//! is, at the source's frontier, the staking count from zero as the re-mirror counts from the contract's deployment;
//! and otherwise at the completed frontier, once it has reached the last mirrored event, so an activation mid-log
//! counts from there. A re-mirror under way with stakes mirrored, or events mirrored past the completed frontier, waits
//! for the next frontier that lines up. The vault's counter is read at the finalised custody frontier's deposit count,
//! zero with none, once every receipt above that frontier carries its event. On a fresh log the staking mirror reads
//! nothing until the counters are recorded, so its first window is checked complete; but where a contract emitted
//! events before the scan's start, it reads to the first frontier the counters wait for. Elsewhere nothing the init
//! reads or the engine refuses stops the mirror, which must reach a frontier that lines up: the init waits and the
//! next poll tries again.

use alloy::primitives::Address;
use anyhow::anyhow;
use engine_core::command::{AdminCommand, Command};
use engine_core::deposits::CustodyCheckpoint;
use engine_core::event::Event;
use engine_core::inputs::{InputCounter, InputCounters, InputCountersInit, InputSource};
use engine_core::protocol::ProtocolVersion;
use engine_core::staking::{Remirror, StakingCheckpoint};
use tokio::sync::mpsc;
use tracing::{debug, info};

use crate::custody::credit::{query, submit};
use crate::custody::evm::inputs::read_counter;
use crate::custody::evm::{BlockRef, DepositWatcher, VaultReader};
use crate::custody::stall::{PollError, Stall};
use crate::sequencer::Request;

/// What the init reads of the engine: whether it is due, and the frontiers it reads the chain at.
#[derive(Clone, Copy)]
struct InitState {
    /// From `V121`, with no counters recorded yet.
    due: bool,
    /// From `V121`.
    counts: bool,
    /// The staking scan's frontiers, once staking is initialised.
    staking: Option<Frontiers>,
    custody: Option<CustodyCheckpoint>,
    /// Every receipt above the custody frontier carries its event (`Engine::receipts_countable`).
    countable: bool,
}

/// The staking scan's frontiers the chain counters line up with.
#[derive(Clone, Copy)]
struct Frontiers {
    completed: Option<StakingCheckpoint>,
    /// The block of the last event mirrored.
    mirrored: Option<u64>,
    remirror: Option<Remirror>,
}

/// What an attempt at the init leaves.
enum Init {
    /// The log records counters.
    Settled,
    /// The log's version counts no inputs, so the init has nothing to do and has raised nothing.
    Uncounted,
    /// The counters wait for a later poll.
    Waiting,
    /// A fresh log's contracts emitted events before the staking scan's start: the counters wait for its first
    /// frontier, which the mirror reads to.
    FirstFrontier,
}

/// Where the chain counters are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Point {
    /// At a staking frontier, the staking contract's count from zero while the carried stakes are mirrored again.
    Frontier { at: BlockRef, remirrored: bool },
    /// Before the staking scan's first window: every count from zero.
    Start,
}

impl Frontiers {
    /// Where the chain counters line up with what the log has consumed, as the module states, or what they wait for.
    fn point(self) -> Result<Point, &'static str> {
        let at = |checkpoint: StakingCheckpoint| BlockRef { number: checkpoint.block, hash: checkpoint.block_hash };
        match (self.remirror, self.completed, self.mirrored) {
            (Some(_), _, Some(_)) => Err("the carried stakes' re-mirror to complete"),
            (Some(pending), ..) => Ok(Point::Frontier { at: at(pending.through), remirrored: true }),
            (None, Some(completed), Some(mirrored)) if mirrored > completed.block => {
                Err("a staking frontier at or past the last mirrored event")
            }
            (None, Some(completed), _) => Ok(Point::Frontier { at: at(completed), remirrored: false }),
            (None, None, Some(_)) => Err("the staking scan's first frontier"),
            (None, None, None) => Ok(Point::Start),
        }
    }
}

impl<V: VaultReader> DepositWatcher<V> {
    /// From `V121`, sequences `InitInputCounters` once the log can take it, as the module states; `release` is the
    /// withdrawal-finality tag's block. Whether the staking mirror reads
    /// this poll: not on a fresh log whose counters wait. A failed read or a refused init waits for the next poll and
    /// raises its stall's alert once, under field `stage` (`Stall::raise_init`), until the counters are recorded.
    /// Error cases:
    /// - fatal: the sequencer has stopped
    pub(in crate::custody::evm) async fn init_input_counters(
        &mut self,
        tx: &mpsc::Sender<Request>,
        release: Option<BlockRef>,
    ) -> Result<bool, PollError> {
        let state = query(tx, |engine| InitState {
            due: engine.protocol_version() >= ProtocolVersion::V121 && engine.input_counters().is_none(),
            counts: engine.protocol_version() >= ProtocolVersion::V121,
            staking: engine.staking().map(|staking| Frontiers {
                completed: staking.completed_through,
                mirrored: staking.mirrored_through,
                remirror: staking.remirror,
            }),
            custody: engine.custody_checkpoint(),
            countable: engine.receipts_countable(),
        })
        .await
        .map_err(PollError::Fatal)?;
        let at_start = state.due
            && !self.chain_sources().is_empty()
            && state.staking.is_some_and(|frontiers| frontiers.point() == Ok(Point::Start));
        let mirrors = match self.try_init_input_counters(tx, release, state).await {
            Ok(Init::Settled) => {
                // The first after a start ends what an earlier process may have left open, as its alerts are unknown.
                match std::mem::replace(&mut self.inputs.init_settled, true) {
                    true => self.inputs.init_alerts.drain(..).for_each(Stall::resolve_init),
                    false => {
                        self.inputs.init_alerts.clear();
                        Stall::resolve_init_all();
                    }
                }
                true
            }
            Ok(Init::Waiting) => !at_start,
            Ok(Init::Uncounted) => true,
            Ok(Init::FirstFrontier) => true,
            Err(PollError::Stalled(stall)) => {
                if self.inputs.init_alerts.contains(&stall.alert()) {
                    debug!("the input counters still wait: {:#}", stall.error());
                } else {
                    stall.raise_init(!at_start);
                    self.inputs.init_alerts.push(stall.alert());
                }
                !at_start
            }
            Err(fatal) => return Err(fatal),
        };
        Ok(mirrors)
    }

    /// `init_input_counters`, its stalls returned, for the engine's `state`.
    /// Error cases:
    /// - stalled: a read fails or lacks a quorum; the vault's counter at the custody frontier counts another number
    ///   than its deposit count; or the engine refuses the init
    /// - fatal: the sequencer has stopped
    async fn try_init_input_counters(
        &mut self,
        tx: &mpsc::Sender<Request>,
        release: Option<BlockRef>,
        state: InitState,
    ) -> Result<Init, PollError> {
        if !state.due {
            return Ok(if state.counts { Init::Settled } else { Init::Uncounted });
        }
        let mut counters = InputCounters::default();
        let chain_at = match self.chain_sources().is_empty() {
            true => None,
            false => {
                let Some(frontiers) = state.staking else {
                    debug!("the input counters wait for InitStaking");
                    return Ok(Init::Waiting);
                };
                match self.chain_counters(frontiers, release, &mut counters).await? {
                    Ok(at) => Some(at),
                    Err(waits) => return Ok(waits),
                }
            }
        };
        let custody_at =
            state.custody.map(|checkpoint| BlockRef { number: checkpoint.block, hash: checkpoint.block_hash });
        let Some(at) = chain_at.or(custody_at).or(release) else {
            debug!("the input counters wait for a final block");
            return Ok(Init::Waiting);
        };
        let Some(deposits) = self.deposit_inputs(release).await? else {
            debug!("the input counters wait for the vault's code at the finalised tag");
            return Ok(Init::Waiting);
        };
        if let Some(deposits) = deposits {
            if !state.countable {
                debug!("the input counters wait for every receipt above the custody frontier to carry its event");
                return Ok(Init::Waiting);
            }
            counters.vault = Some(self.vault_counter(state.custody, deposits).await?);
        }
        let init = InputCountersInit { block: at.number, block_hash: at.hash, counters };
        let events = submit(tx, Command::Admin(AdminCommand::InitInputCounters(init.clone()))).await?;
        // Recorded only where the engine says it applied them: a refusal on their merits, or of the command as a whole
        // at the dispute's horizon, waits for the next poll.
        if !events.contains(&Event::AdminApplied) {
            let refused = events.iter().find_map(|event| match event {
                Event::AdminRejected { reason } => Some(reason.clone()),
                Event::TraceHorizonRefused { horizon, .. } => {
                    Some(format!("refused at the dispute's horizon of {horizon} units"))
                }
                _ => None,
            });
            let reason = refused.unwrap_or_else(|| format!("no outcome among {events:?}"));
            return Err(PollError::inconsistent(anyhow!("the engine did not record the input counters: {reason}")));
        }
        info!(block = init.block, counters = ?init.counters, "input counters recorded");
        Ok(Init::Settled)
    }

    /// Reads each mirrored contract's counter into `counters` where they line up with `frontiers`, and returns the
    /// block read, or what they wait for, logged.
    /// Error cases:
    /// - stalled: a read fails or lacks a quorum
    async fn chain_counters(
        &self,
        frontiers: Frontiers,
        release: Option<BlockRef>,
        counters: &mut InputCounters,
    ) -> Result<Result<BlockRef, Init>, PollError> {
        let point = match frontiers.point() {
            Ok(point) => point,
            Err(waits) => {
                debug!("the input counters wait for {waits}");
                return Ok(Err(Init::Waiting));
            }
        };
        let (at, remirrored) = match point {
            Point::Frontier { at, remirrored } => (at, remirrored),
            Point::Start => {
                let before = self.start_block.saturating_sub(1);
                if release.is_none_or(|tag| tag.number < before) {
                    debug!(before, "the input counters wait for the block before the staking scan's start");
                    return Ok(Err(Init::Waiting));
                }
                (BlockRef { number: before, hash: self.header_at(before).await?.hash }, false)
            }
        };
        for (source, contract) in self.chain_sources() {
            let counter = read_counter(&self.vault, at, contract).await?;
            // The carried stakes mirrored again count the staking contract's events from its deployment.
            let from_zero = source == InputSource::Staking && remirrored;
            counters.set(source, if from_zero { counter.map(|_| InputCounter::default()) } else { counter });
        }
        let emitted = InputSource::ALL.iter().any(|source| counters.get(*source).is_some_and(|c| c.count != 0));
        if matches!(point, Point::Start) && emitted {
            info!(
                block = at.number,
                "a mirrored contract emitted events before the staking scan's start: the input counters wait for its \
                 first frontier"
            );
            return Ok(Err(Init::FirstFrontier));
        }
        Ok(Ok(at))
    }

    /// The vault's counter at `custody`, the finalised custody frontier: its deposit count and `deposits`' running
    /// hash after them, read there; zero with no frontier.
    /// Error cases:
    /// - stalled: a read fails or lacks a quorum, or `deposits` counts another number than the deposit count there
    async fn vault_counter(
        &self,
        custody: Option<CustodyCheckpoint>,
        deposits: Address,
    ) -> Result<InputCounter, PollError> {
        let Some(checkpoint) = custody.filter(|checkpoint| checkpoint.deposit_count > 0) else {
            return Ok(InputCounter::default());
        };
        let at = BlockRef { number: checkpoint.block, hash: checkpoint.block_hash };
        let counted = read_counter(&self.vault, at, deposits).await?;
        match counted {
            Some(counter) if counter.count == checkpoint.deposit_count => Ok(counter),
            _ => Err(PollError::inconsistent(anyhow!(
                "the vault's deposit counter {deposits} counts {counted:?} at block {}, not its {} deposits",
                checkpoint.block,
                checkpoint.deposit_count
            ))),
        }
    }
}

#[cfg(test)]
mod tests;
