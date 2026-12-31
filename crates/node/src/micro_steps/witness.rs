//! `engine replay --micro-steps --witness`: each unit of a published log from `V116` on runs again from a pruned
//! witness (`engine_core::witness`), as a replay dispute's proof runs it, beside the whole replay. The witness gives
//! the union of the list an honest side posts, from the unit's reads on the whole state, and a padding of genuine
//! accounts and an address that holds none, which must not change what the unit does: the step from it must reach the
//! claim, state root and continuation hash, the whole replay reaches. A unit that returns to a restore point of the
//! dispute's horizon reads, and is witnessed at, the state there.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, bail, ensure};
use engine_core::Engine;
use engine_core::eip712::B256;
use engine_core::machine::{Claim, Continuation};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;
use engine_core::witness::{Builder, Listed, WitnessError, honest_lists};

use crate::log::{self, CommandEntry, LogEntry, SegmentedLog};
use crate::micro_steps::input_of;

/// What a command's units did from their witnesses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Witnessed {
    pub seq: u64,
    /// The units run from a witness, each to the whole replay's claim.
    pub proved: u64,
    /// The units that changed custody state in protocol versions up to `V118`, or started the custody indexes, which a
    /// step rejects.
    pub custody: u64,
    /// The units of an activation's walks, which a step refuses: no root before them bounds what they count or move.
    pub activation: u64,
    /// The most addresses one unit's witness gave, after family expansion.
    pub widest: u64,
}

/// An address that holds no account, which pads every list.
const ABSENT: AccountId = AccountId([0xfe; 20]);

/// Runs `command` on `lead` and `whole` unit by unit, each unit from `V116` on also from the witness of its honest
/// list padded with the genuine accounts beside it and an absent address, built from `whole` before the unit.
/// Error cases:
/// - a unit is refused, or its step from the witness reaches another claim than the whole replay, or is refused for
///   anything but a custody change in protocol versions up to `V118` or an activation's walk
pub(crate) fn witness_command(
    lead: &mut Engine,
    whole: &mut Engine,
    command: &CommandEntry,
) -> anyhow::Result<Witnessed> {
    let seq = command.sequenced.seq;
    let (input, chunked) = input_of(command)?;
    let init = || Continuation::init(seq, command.sequenced.ts, input.commitment(), chunked);
    let (mut ahead, mut behind) = (init(), init());
    let mut witnessed = Witnessed { seq, ..Witnessed::default() };
    while behind.halted().is_none() {
        let report;
        (ahead, report) = lead.step(ahead, &input).with_context(|| format!("seq {seq} refused a unit"))?;
        let claim = if whole.protocol_version() >= ProtocolVersion::V116 {
            let root = B256::from(whole.state_root());
            let returned = report.restored.and_then(|_| whole.return_state(&behind));
            let (stood, builder) = match &returned {
                Some(point) => (point, Builder::returning(point, root)),
                None => (&*whole, Builder::new(whole)),
            };
            let (list, keep) = honest_lists(stood, command.sequenced.ts, &report.reads);
            let padding = padding(stood, &list);
            match builder.prove(&behind, &input, [list, padding], keep) {
                Ok((_, outcome)) => {
                    witnessed.proved += 1;
                    witnessed.widest = witnessed.widest.max(outcome.weights[0] + outcome.weights[1]);
                    Some(outcome.claim)
                }
                Err(WitnessError::Custody) => {
                    witnessed.custody += 1;
                    None
                }
                Err(WitnessError::Activation) => {
                    witnessed.activation += 1;
                    None
                }
                Err(error) => bail!("seq {seq} unit {} from its witness: {error}", behind.units()),
            }
        } else {
            None
        };
        behind = whole.step(behind, &input).with_context(|| format!("seq {seq} refused a unit"))?.0;
        if let Some(claim) = claim {
            let after = Claim { root: B256::from(whole.state_root()), continuation: behind.hash() };
            ensure!(claim == after, "seq {seq} unit {}: its witness reaches another claim", behind.units() - 1);
        }
    }
    Ok(witnessed)
}

/// The genuine account just above the highest the list names, if any, and an address that holds none.
fn padding(engine: &Engine, list: &[Listed]) -> Vec<Listed> {
    let listed: BTreeSet<AccountId> = list
        .iter()
        .filter_map(|listed| if let Listed::Account(account) = listed { Some(*account) } else { None })
        .collect();
    let above =
        listed.last().and_then(|last| engine.accounts().keys().find(|other| *other > last && !listed.contains(other)));
    above.copied().into_iter().chain([ABSENT]).map(Listed::Account).collect()
}

/// Replays the log at `path`, a directory or a file, unit by unit and each unit from `V116` on from its witness,
/// calling `report` with each command's.
/// Error cases:
/// - the log cannot be read, or a command fails `witness_command`
/// - the state at a checkpoint does not have its root
pub(crate) fn replay(path: &Path, mut report: impl FnMut(&Witnessed)) -> anyhow::Result<u64> {
    let dir = fs::metadata(path).with_context(|| format!("no readable log at {}", path.display()))?.is_dir();
    let (mut lead, mut whole) = (Engine::new(), Engine::new());
    let mut commands = 0;
    let mut visit = |entry: LogEntry| -> anyhow::Result<()> {
        match entry {
            LogEntry::Command(command) => {
                report(&witness_command(&mut lead, &mut whole, &command)?);
                commands += 1;
            }
            LogEntry::Checkpoint(checkpoint) => {
                let root = format!("0x{}", hex::encode(whole.state_root()));
                if whole.last_seq() != Some(checkpoint.seq) || root != checkpoint.root {
                    bail!(
                        "the state from witnesses at seq {} has root {root}, not {}",
                        checkpoint.seq,
                        checkpoint.root
                    );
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

/// Test-only: keeps off the output the panics a step from a pruned witness ends with when it reads what the witness
/// left out (`witness::Missing`), passing every other panic to the hook in place before. The hook is the process's,
/// set once.
#[cfg(test)]
fn quiet_missing() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let earlier = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if info.payload().downcast_ref::<engine_core::witness::Missing>().is_none() {
                earlier(info);
            }
        }));
    });
}

/// `engine replay --micro-steps --witness`: prints each command's units proved from witnesses, then the totals.
/// Error cases:
/// - as `replay`
pub fn run(path: &Path) -> anyhow::Result<()> {
    let (mut proved, mut custody, mut activation, mut widest) = (0, 0, 0, 0);
    let commands = replay(path, |witnessed| {
        if witnessed.proved + witnessed.custody + witnessed.activation > 0 {
            println!(
                "seq {}: {} units from witnesses, {} custody and {} activation units refused, widest {} addresses",
                witnessed.seq, witnessed.proved, witnessed.custody, witnessed.activation, witnessed.widest
            );
        }
        proved += witnessed.proved;
        custody += witnessed.custody;
        activation += witnessed.activation;
        widest = widest.max(witnessed.widest);
    })?;
    println!(
        "witnesses verified: {commands} commands, {proved} units from witnesses to the whole replay's claims, {custody} \
         custody and {activation} activation units refused, widest {widest} addresses"
    );
    Ok(())
}

/// What dropping the members of one kind from witnesses gave: how many were dropped, and how many of those steps were
/// refused; every other one reached the honest witness's claim.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Omitted {
    pub dropped: u64,
    pub refused: u64,
}

/// A kind of member a witness gives: its name, and whether a member's path in the witness is of it.
#[cfg(test)]
pub(crate) type MemberKind = (&'static str, fn(&[String]) -> bool);

/// Replays the log at `path` as `replay` does, and from each unit's honest witness drops, one at a time, each member
/// whose path in the witness `kinds` matches, naming the kind; a step from a witness missing it must be refused or
/// reach the honest claim.
/// Error cases:
/// - as `replay`, or a step from a witness missing a member reaches another claim
#[cfg(test)]
pub(crate) fn omit_each(
    path: &Path,
    kinds: &[MemberKind],
) -> anyhow::Result<std::collections::BTreeMap<&'static str, Omitted>> {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    quiet_missing();
    let mut omitted: std::collections::BTreeMap<&'static str, Omitted> = std::collections::BTreeMap::new();
    let (mut lead, mut whole) = (Engine::new(), Engine::new());
    let mut visit = |entry: LogEntry| -> anyhow::Result<()> {
        let LogEntry::Command(command) = entry else { return Ok(()) };
        let seq = command.sequenced.seq;
        let (input, chunked) = input_of(&command)?;
        let init = || Continuation::init(seq, command.sequenced.ts, input.commitment(), chunked);
        let (mut ahead, mut behind) = (init(), init());
        while behind.halted().is_none() {
            let report;
            (ahead, report) = lead.step(ahead, &input)?;
            if whole.protocol_version() >= ProtocolVersion::V116 {
                whole.state_root();
                let (list, keep) = honest_lists(&whole, command.sequenced.ts, &report.reads);
                if let Ok((witness, outcome)) = Builder::new(&whole).prove(&behind, &input, [list, Vec::new()], keep) {
                    for member in witness.members() {
                        let Some((kind, _)) = kinds.iter().find(|(_, matches)| matches(&member)) else { continue };
                        let path: Vec<&str> = member.iter().map(String::as_str).collect();
                        let Some(pruned) = witness.without(&path) else { continue };
                        let tally = omitted.entry(kind).or_default();
                        tally.dropped += 1;
                        match catch_unwind(AssertUnwindSafe(|| pruned.step(&input))) {
                            Ok(Ok(stepped)) => {
                                ensure!(stepped.claim == outcome.claim, "seq {seq}: without {member:?}, another claim")
                            }
                            Ok(Err(_)) | Err(_) => tally.refused += 1,
                        }
                    }
                }
            }
            behind = whole.step(behind, &input)?.0;
        }
        Ok(())
    };
    let dir = fs::metadata(path).with_context(|| format!("no readable log at {}", path.display()))?.is_dir();
    if dir {
        SegmentedLog::open_while_writing(path, &mut visit).map(drop)?;
    } else {
        log::read_file(path, &mut visit)?;
    }
    Ok(omitted)
}
