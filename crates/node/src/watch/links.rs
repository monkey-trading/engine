//! The roots of rebuilt interval links, which the watcher replays its copy to.
//!
//! The log holds a rebuilt link after the commands since its seq (`LogEntry::Link`). The replica has passed that seq
//! when it reads the entry, so it holds no root there. For a posting at such a seq, the watcher replays its copy from
//! the first command to the seq on a blocking thread (`LogClaims::command_claims`). It then judges the posted root
//! against the root that replay reaches, as it judges any posting against its replay. A posting whose root the
//! replay does not reach is a root mismatch, which a replay dispute then takes.

use std::collections::BTreeMap;

use engine_core::eip712::B256;
use engine_core::types::Millis;
use futures_util::FutureExt;
use tokio::task::JoinHandle;
use tracing::warn;

use crate::dispute::claims::{CommandClaim, LogClaims};
use crate::standby::Follower;
use crate::watch::check::Verdict;

/// The replays of the copy to each rebuilt link's seq a posting names.
#[derive(Default)]
pub(super) struct LinkRoots {
    checks: BTreeMap<u64, Check>,
}

/// A replay to a link's seq.
enum Check {
    Running(JoinHandle<anyhow::Result<(CommandClaim, Millis)>>),
    /// What the copy replays to after the command at the seq, and that command's stamp.
    Reached((CommandClaim, Millis)),
    /// The replay failed, so the root stays unchecked.
    Failed,
}

impl LinkRoots {
    /// The verdict on `posted`, a posting's root at `seq`, when the copy holds a rebuilt link at `seq` and no checkpoint
    /// entry there: waiting while the replay to `seq` runs, then whether the replay reaches `posted`. A replay that
    /// fails leaves the root unchecked, which `fields` reports. `None` for a seq the copy holds no link at, or holds a
    /// root at.
    pub(super) fn verdict(&mut self, seq: u64, posted: B256, follower: &Follower) -> Option<Verdict> {
        let replica = follower.replica();
        if replica.rebuilt_link(seq).is_none() || replica.root_at(seq).is_some() {
            return None;
        }
        let check = self.checks.entry(seq).or_insert_with(|| {
            let copy = follower.log_source().0;
            let replay = move || {
                let claim = LogClaims::new(&copy).command_claims(&[seq + 1])?[0];
                Ok((claim, crate::replay_audit::links::stamp_at(&copy, seq)?))
            };
            Check::Running(tokio::task::spawn_blocking(replay))
        });
        if let Check::Running(handle) = check {
            let Some(done) = handle.is_finished().then(|| handle.now_or_never()).flatten() else {
                return Some(Verdict::Waiting);
            };
            *check = match done.map_err(anyhow::Error::from).and_then(|claim| claim) {
                Ok(claim) => Check::Reached(claim),
                Err(e) => {
                    warn!(seq, "the copy does not replay to the rebuilt link's seq, whose root stays unchecked: {e:#}");
                    Check::Failed
                }
            };
        }
        Some(match check {
            Check::Reached((claim, _)) if claim.root != posted => Verdict::Differs { held: Some(claim.root) },
            _ => Verdict::Matches,
        })
    }

    /// Whether a replay to a rebuilt link at `seq` is still running.
    pub(super) fn running(&self, seq: u64) -> bool {
        matches!(self.checks.get(&seq), Some(Check::Running(_)))
    }

    /// The command prefix the copy's log holds after the command at `seq`, and that command's stamp, once a replay to a
    /// rebuilt link there has reached them.
    pub(super) fn reached(&self, seq: u64) -> Option<(B256, Millis)> {
        match self.checks.get(&seq) {
            Some(Check::Reached((claim, stamp))) => Some((claim.logged, *stamp)),
            _ => None,
        }
    }

    /// Lets go of the replays at seqs `keep` does not name.
    pub(super) fn retain(&mut self, keep: impl Fn(u64) -> bool) {
        self.checks.retain(|seq, _| keep(*seq));
    }
}
