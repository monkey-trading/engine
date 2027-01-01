//! The roots of rebuilt interval links, which the watcher replays its copy to.
//!
//! The log holds a rebuilt link after the commands since its seq (`LogEntry::Link`). The replica has passed that seq
//! when it reads the entry, so it holds no root there. For a posting at such a seq, the watcher replays its copy from
//! the first command to the seq on a thread of its own (`LogClaims::command_states`). It then judges the posted root,
//! prefix, stamp and inputs digest against what that replay reaches, as it judges any posting against its replay. A
//! posting whose root the replay does not reach is a root mismatch, which a replay dispute then takes. The thread is
//! not joined: a watcher that stops while a replay runs does not wait for it.

use std::collections::BTreeMap;

use engine_core::eip712::B256;
use engine_core::types::Millis;
use tracing::warn;

use crate::dispute::claims::{CommandClaim, LogClaims};
use crate::standby::Follower;
use crate::watch::check::Verdict;

/// The replays of the copy to each rebuilt link's seq a posting names.
#[derive(Default)]
pub(super) struct LinkRoots {
    checks: BTreeMap<u64, Check>,
}

/// What a replay to a link's seq reaches: the claim after the command there, that command's stamp, and the inputs
/// digest and input counters after it.
#[derive(Clone, Copy)]
pub(super) struct Reached {
    pub claim: CommandClaim,
    pub stamp: Millis,
    pub inputs: B256,
    pub counters: crate::sequencer::replay::Counters,
}

/// A replay to a link's seq.
enum Check {
    Running(std::thread::JoinHandle<anyhow::Result<Reached>>),
    Reached(Box<Reached>),
    /// The replay failed, so the root stays unchecked.
    Failed,
}

impl LinkRoots {
    /// Returns the verdict on `posted`, a posting's root at `seq`, where the copy holds a rebuilt link and no root.
    /// The first call starts a replay of the copy to `seq`. The verdict waits until `poll` takes what the replay
    /// reached, and then says whether the replay reached `posted`. A replay that fails, or whose thread cannot start,
    /// leaves the root unchecked, which `fields` reports. Returns `None` for a seq where the copy holds no link, or
    /// holds a root.
    pub(super) fn verdict(&mut self, seq: u64, posted: B256, follower: &Follower) -> Option<Verdict> {
        let replica = follower.replica();
        if replica.rebuilt_link(seq).is_none() || replica.root_at(seq).is_some() {
            return None;
        }
        let check = self.checks.entry(seq).or_insert_with(|| {
            let copy = follower.log_source().0;
            let replay = move || {
                let (claim, inputs, counters) = LogClaims::new(&copy).command_states(&[seq + 1])?[0];
                let stamp = crate::replay_audit::links::stamp_at(&copy, seq)?;
                Ok(Reached { claim, stamp, inputs, counters })
            };
            match std::thread::Builder::new().name("link-replay".into()).spawn(replay) {
                Ok(handle) => Check::Running(handle),
                Err(e) => {
                    warn!(seq, "the replay to the rebuilt link's seq cannot start, so its root stays unchecked: {e:#}");
                    Check::Failed
                }
            }
        });
        Some(match check {
            Check::Running(_) => Verdict::Waiting,
            Check::Reached(reached) if reached.claim.root != posted => {
                Verdict::Differs { held: Some(reached.claim.root) }
            }
            _ => Verdict::Matches,
        })
    }

    /// Takes what each replay that has ended reached. A poll calls `poll` once, before it judges the postings' input
    /// counters and their roots. So both judgments see the same replays ended, and a posting that the root's judgment
    /// settles has had its counters judged on the same replay.
    pub(super) fn poll(&mut self) {
        for (seq, check) in &mut self.checks {
            if !matches!(check, Check::Running(handle) if handle.is_finished()) {
                continue;
            }
            let Check::Running(handle) = std::mem::replace(check, Check::Failed) else { unreachable!("matched above") };
            let done = handle.join().unwrap_or_else(|_| Err(anyhow::anyhow!("the replay's thread panicked")));
            *check = match done {
                Ok(reached) => Check::Reached(Box::new(reached)),
                Err(e) => {
                    warn!(seq, "the copy does not replay to the rebuilt link's seq, whose root stays unchecked: {e:#}");
                    Check::Failed
                }
            };
        }
    }

    /// Whether a replay to a rebuilt link at `seq` is still running.
    pub(super) fn running(&self, seq: u64) -> bool {
        matches!(self.checks.get(&seq), Some(Check::Running(_)))
    }

    /// What a replay to a rebuilt link at `seq` reached, once it has.
    pub(super) fn reached(&self, seq: u64) -> Option<Reached> {
        match self.checks.get(&seq) {
            Some(Check::Reached(reached)) => Some(**reached),
            _ => None,
        }
    }

    /// Lets go of the replays at seqs `keep` does not name.
    pub(super) fn retain(&mut self, keep: impl Fn(u64) -> bool) {
        self.checks.retain(|seq, _| keep(*seq));
    }
}
