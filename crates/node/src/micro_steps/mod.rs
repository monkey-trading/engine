//! `engine replay --micro-steps`: a published log's commands run again unit by unit (`Engine::step`), each from
//! INIT to HALT. These are the units that a replay dispute divides a command into. The dispute's guest proves one
//! such unit (`engine_core::guest`). A command's units must release the events the log holds and halt at the entry's
//! identity in the log's command prefix (`log::command_digest`), and the state at each checkpoint must have the
//! checkpoint's root.
//! Each command's units and the most entries one of its units read are reported. With `--witness` each unit from
//! `V116` on also runs from a pruned witness (`witness`).

pub mod witness;

use std::fs;
use std::path::Path;

use anyhow::{Context, bail, ensure};
use engine_core::Engine;
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation};

use crate::log::{self, CommandEntry, LogEntry, SegmentedLog};

/// What one command did, run unit by unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SteppedCommand {
    pub seq: u64,
    /// The units from INIT to HALT.
    pub units: u64,
    /// The most entries one unit read.
    pub largest_read: u64,
    /// The units that only put pending event bytes into the digest.
    pub drains: u64,
}

/// Runs `command` on `engine` unit by unit, from INIT to HALT, its seal as the command prefix spells it.
/// Error cases:
/// - the entry was written before events were logged, or its seal does not encode
/// - a unit is refused, or the units release other events than the entry holds or halt at another digest
pub(crate) fn step_command(engine: &mut Engine, command: &CommandEntry) -> anyhow::Result<SteppedCommand> {
    let seq = command.sequenced.seq;
    let logged = command.events.as_ref().with_context(|| format!("seq {seq} was written before events were logged"))?;
    let (input, chunked) = input_of(command)?;
    let mut continuation = Continuation::init(seq, command.sequenced.ts, input.commitment(), chunked);
    let (mut events, mut largest_read, mut drains): (Vec<Event>, u64, u64) = (Vec::new(), 0, 0);
    while continuation.halted().is_none() {
        let report;
        (continuation, report) =
            engine.step(continuation, &input).with_context(|| format!("seq {seq} refused a unit"))?;
        largest_read = largest_read.max(report.reads.entries());
        drains += u64::from(report.drain);
        // A unit that returned to a horizon restore point undoes the events released after it.
        if let Some(kept) = report.restored {
            events.truncate(usize::try_from(kept).expect("a count of events held in memory"));
        }
        events.extend(report.events);
    }
    ensure!(&events == logged, "seq {seq}: its units release other events than the log holds");
    let digest = continuation.halted().expect("halted above");
    ensure!(digest.0 == log::command_digest(command)?, "seq {seq}: HALT's digest is not the entry's");
    Ok(SteppedCommand { seq, units: continuation.units(), largest_read, drains })
}

/// The input a dispute takes for `command`, its seal spelt as the command prefix spells it, and whether its entry
/// hashes in chunks, as a v2 seal's does.
/// Error cases:
/// - the seal does not encode
pub(crate) fn input_of(command: &CommandEntry) -> anyhow::Result<(CommandInput, bool)> {
    let chunked = command.seal.as_ref().is_some_and(|seal| seal.is_v2());
    let seal = match command.seal.as_ref() {
        Some(seal) => Some(seal.respelt()?.unwrap_or_else(|| seal.clone())),
        None => None,
    };
    let seal = seal.map(|seal| serde_json::to_vec(&seal)).transpose().context("encoding the seal")?;
    Ok((CommandInput::new(command.sequenced.clone(), seal), chunked))
}

/// Replays the log at `path`, a directory or a file, unit by unit, calling `report` with each command's units.
/// Error cases:
/// - the log cannot be read, or a command fails `step_command`
/// - the state at a checkpoint does not have its root
pub(crate) fn replay(path: &Path, mut report: impl FnMut(&SteppedCommand)) -> anyhow::Result<u64> {
    let dir = fs::metadata(path).with_context(|| format!("no readable log at {}", path.display()))?.is_dir();
    let mut engine = Engine::new();
    let mut commands = 0;
    let mut visit = |entry: LogEntry| -> anyhow::Result<()> {
        match entry {
            LogEntry::Command(command) => {
                report(&step_command(&mut engine, &command)?);
                commands += 1;
            }
            LogEntry::Checkpoint(checkpoint) => {
                let root = format!("0x{}", hex::encode(engine.state_root()));
                if engine.last_seq() != Some(checkpoint.seq) || root != checkpoint.root {
                    bail!("the state unit by unit at seq {} has root {root}, not {}", checkpoint.seq, checkpoint.root);
                }
            }
            _ => {}
        }
        Ok(())
    };
    if dir {
        SegmentedLog::open_while_writing(path, &mut visit).map(drop)?;
    } else {
        log::read_file(path, &mut visit)?;
    }
    Ok(commands)
}

/// `engine replay --micro-steps`: prints each command's units and its largest read, then the totals; with `witness`,
/// then runs each unit again from its witness (`witness::run`).
/// Error cases:
/// - as `replay`, or with `witness` as `witness::run`
pub fn run(path: &Path, witness: bool) -> anyhow::Result<()> {
    let (mut units, mut largest): (u64, Option<SteppedCommand>) = (0, None);
    let commands = replay(path, |stepped| {
        println!("seq {}: {} units, largest read {} entries", stepped.seq, stepped.units, stepped.largest_read);
        units += stepped.units;
        if largest.as_ref().is_none_or(|held| stepped.largest_read > held.largest_read) {
            largest = Some(stepped.clone());
        }
    })?;
    let largest = largest
        .map_or_else(String::new, |held| format!(", largest read {} entries at seq {}", held.largest_read, held.seq));
    println!("micro-steps verified: {commands} commands in {units} units{largest}");
    if witness {
        witness::run(path)?;
    }
    Ok(())
}

/// A dev scenario's log at `path` run unit by unit (`replay`), as `engine replay --micro-steps` runs it, each command
/// to its logged events and entry digest and each checkpoint to its root; prints and returns the commands, their units
/// and the largest read.
/// Error cases:
/// - as `replay`
#[cfg(test)]
pub(crate) fn replay_scenario(path: &Path) -> anyhow::Result<(u64, u64, u64)> {
    let (mut units, mut largest) = (0, 0);
    let commands = replay(path, |stepped| {
        units += stepped.units;
        largest = largest.max(stepped.largest_read);
    })?;
    println!("    engine replay --micro-steps: {commands} commands in {units} units, largest read {largest} entries");
    Ok((commands, units, largest))
}

#[cfg(test)]
mod tests;
