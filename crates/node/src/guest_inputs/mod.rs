//! `engine guest-inputs`: the inputs the replay dispute's zkVM guest reads (`engine_core::guest`) for micro-steps of a
//! published log, each beside the statement its proof must make, for the guest's executor and prover (`guest/host`).
//! Each statement binds the deployment and the release the checkpoint covering its step names, and the game. Each
//! input is written to `<out>/<seq>-<unit>-<kind>.input`, its statement, the guest's output computed natively, to the
//! same name with `.statement` added, once the step from its witness has reached the claim the whole replay reaches.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use alloy::primitives::Address;
use anyhow::{Context, bail};
use clap::Args;
use engine_core::eip712::B256;
use engine_core::guest::{Binding, Inputs, Selection, StepInput};

use crate::PublishedLog;
use crate::log::{self, LogEntry, SegmentedLog};
use crate::micro_steps::input_of;

/// `engine guest-inputs`' arguments.
#[derive(Args)]
pub struct GuestInputsArgs {
    /// The published log, as `engine replay --log` takes it.
    #[arg(short, long)]
    log: PublishedLog,
    /// The directory the inputs go into, new or empty.
    #[arg(long)]
    out: PathBuf,
    /// A micro-step to write, `SEQ:UNIT`, the unit counted from the command's first; repeat for each.
    #[arg(long = "at", required_unless_present = "each_kind")]
    at: Vec<At>,
    /// The first micro-step of each kind the step proves, from `V116` on, instead.
    #[arg(long, conflicts_with = "at")]
    each_kind: bool,
    /// The dispute game the statements name; the zero address by default.
    #[arg(long, default_value_t = Address::ZERO)]
    game: Address,
}

/// A micro-step named on the command line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct At {
    seq: u64,
    unit: u64,
}

impl FromStr for At {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> anyhow::Result<Self> {
        let (seq, unit) = text.split_once(':').context("a micro-step is SEQ:UNIT")?;
        Ok(Self { seq: seq.parse().context("the seq")?, unit: unit.parse().context("the unit")? })
    }
}

/// `engine guest-inputs`: writes the inputs and prints each one's name.
/// Error cases:
/// - the log cannot be read, or the output directory is not new or empty
/// - a named micro-step is not in the log, is past the log's last checkpoint, is under a version before `V116`, or is
///   one a step refuses
/// - a step from its witness reaches another claim than the whole replay
pub fn run(args: GuestInputsArgs) -> anyhow::Result<()> {
    if args.out.exists() && fs::read_dir(&args.out)?.next().is_some() {
        bail!("{} is not empty: the inputs go into a new or empty directory", args.out.display());
    }
    fs::create_dir_all(&args.out)?;
    let log = args.log.local(None)?;
    let selection = if args.each_kind {
        Selection::EachKind
    } else {
        Selection::At(args.at.iter().map(|at| (at.seq, at.unit)).collect())
    };
    let written = write(log.path(), &args.out, selection, args.game)?;
    for input in &written {
        println!("{}", input.name());
    }
    println!("guest inputs: {} written to {}", written.len(), args.out.display());
    Ok(())
}

/// Replays the log at `path` unit by unit and writes the selected micro-steps' inputs and statements into `out`, each
/// bound to the checkpoint covering it; the commands past the last checkpoint, which no checkpoint covers, give none.
/// Error cases:
/// - as `run`
pub(crate) fn write(path: &Path, out: &Path, selection: Selection, game: Address) -> anyhow::Result<Vec<StepInput>> {
    let covering = checkpoints(path)?;
    let named: Vec<u64> = match &selection {
        Selection::At(steps) | Selection::Sampled(steps) => steps.iter().map(|(seq, _)| *seq).collect(),
        Selection::EachKind => Vec::new(),
    };
    let mut inputs = Inputs::new(selection);
    let mut written = Vec::new();
    visit(path, |entry| {
        let LogEntry::Command(command) = entry else { return Ok(()) };
        let seq = command.sequenced.seq;
        let Some((chain_id, vault, release)) = covering_of(&covering, seq) else {
            if named.contains(&seq) {
                bail!("no checkpoint covers seq {seq}, so no dispute names its steps");
            }
            return Ok(());
        };
        let binding = Binding { chain_id, vault, game, release, step: 0 };
        let (input, chunked) = input_of(&command)?;
        for step in inputs.command(&input, chunked, binding)? {
            fs::write(out.join(step.name()), &step.input)?;
            fs::write(out.join(format!("{}.statement", step.name())), &step.statement)?;
            written.push(step);
        }
        Ok(())
    })?;
    inputs.finish()?;
    Ok(written)
}

/// The chain id, vault and release of the checkpoint covering `seq` in `checkpoints`, the first at or after it, which
/// is the one a dispute over the command at `seq` names; `None` past the last.
fn covering_of(checkpoints: &BTreeMap<u64, (u64, Address, B256)>, seq: u64) -> Option<(u64, Address, B256)> {
    checkpoints.range(seq..).next().map(|(_, covering)| *covering)
}

/// The chain id, vault and release each checkpoint of the log at `path` names, by its seq: zero for a checkpoint that
/// names no domain, and no release for one with no v3 fields.
/// Error cases:
/// - the log cannot be read
fn checkpoints(path: &Path) -> anyhow::Result<BTreeMap<u64, (u64, Address, B256)>> {
    let mut covering = BTreeMap::new();
    visit(path, |entry| {
        if let LogEntry::Checkpoint(checkpoint) = entry {
            let (chain_id, vault) =
                checkpoint.domain.map_or((0, Address::ZERO), |domain| (domain.chain_id, Address::from(domain.vault.0)));
            let release = checkpoint.v3.map(|v3| v3.assignment.release).unwrap_or_default();
            covering.insert(checkpoint.seq, (chain_id, vault, release));
        }
        Ok(())
    })?;
    Ok(covering)
}

/// Reads each entry of the log at `path`, a directory or a file.
/// Error cases:
/// - the log cannot be read, or `each` fails
fn visit(path: &Path, mut each: impl FnMut(LogEntry) -> anyhow::Result<()>) -> anyhow::Result<()> {
    let dir = fs::metadata(path).with_context(|| format!("no readable log at {}", path.display()))?.is_dir();
    if dir { SegmentedLog::open_while_writing(path, &mut each).map(drop) } else { log::read_file(path, &mut each) }
}

#[cfg(test)]
mod tests;
