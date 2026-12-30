//! Follows a side's log for the replay dispute's states. The follower replays the log as it grows, from the newest
//! daily snapshot it can start from, and stores the engine's state at each checkpoint entry it passes.
//!
//! Each pass reads the log again from the last command the follower applied. It therefore meets a checkpoint entry
//! written after that command since the last pass. It also finds a log cut back or replaced under it, which no longer
//! holds that command as it was. The stored states and claims then belong to a history the log no longer holds. The
//! store forgets them, and the follower starts again from its base.
//!
//! At each checkpoint entry the follower computes its engine's state root, which also drops the engine's record of the
//! keys that changed. A follower that checks roots, as the trading server's does over its own log, starts again from
//! its base when the root is not the entry's. Its engine then holds a command the log no longer holds as it was. A
//! follower that has just started from its base takes each root it does not reach as false. It warns once for each,
//! and follows on past it, storing no state there.
//!
//! A command that fails to apply may leave the engine part way through it, so the next pass starts again from the base.
//! A pass that stops because what owns the follower stopped keeps its engine and the stored states.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{bail, ensure};
use engine_core::Engine;
use engine_core::eip712::B256;
use tracing::{debug, info, warn};

use crate::dispute::claims::{LogClaims, extend};
use crate::dispute::states::States;
use crate::log::{self, LogEntry};

/// How many failed passes in a row a follower takes before it raises `replay_states_stalled`: ten, about 50 seconds at
/// at a pass every 5 seconds. A pass fails now and then while the log's last line is still being written, which the
/// next pass reads whole, so one failure raises nothing.
const QUIET_FAILURES: u32 = 10;

/// Where a follower stands: its engine after `applied` commands, and the prefixes there.
struct At {
    engine: Engine,
    prefix: [u8; 32],
    logged: [u8; 32],
    applied: u64,
    /// The identity of the last command applied, as the log's entry gives it. A base's last command is read on the
    /// first pass from it.
    last: Option<[u8; 32]>,
    /// The position of the last checkpoint entry the follower stored a state at. A pass that reads that entry again
    /// encodes nothing.
    stored: u64,
}

/// How a pass ended.
enum Passed {
    /// The log holds what the follower applied.
    Followed,
    /// The log no longer holds the last command applied as it was.
    Replaced,
    /// The root at a checkpoint entry is not the entry's.
    WrongRoot(u64),
    /// What owns the follower stopped.
    Stopped,
}

/// A follower of one log, storing its states in a store the games share.
pub(crate) struct Follower {
    log: LogClaims,
    states: Arc<States>,
    at: Option<At>,
    failures: u32,
    /// Whether a root that is not a checkpoint entry's starts the follower again.
    checks_roots: bool,
    /// The positions of checkpoint entries whose roots a replay from the follower's base does not reach. Those roots
    /// are false, and the follower follows on past them.
    false_roots: BTreeSet<u64>,
    /// Set when what owns the follower stops, so a long pass on a blocking thread ends at its next command and the
    /// process can exit.
    stop: Arc<AtomicBool>,
}

/// Sets the flag it holds when it drops, which ends a follower's pass at its next command.
pub(crate) struct Stopper(pub Arc<AtomicBool>);

impl Drop for Stopper {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl Follower {
    /// Returns a follower of `log`, storing its states in `states`. It starts at its first pass.
    pub(crate) fn new(log: LogClaims, states: Arc<States>) -> Self {
        Self {
            log,
            states,
            at: None,
            failures: 0,
            checks_roots: false,
            false_roots: BTreeSet::new(),
            stop: Arc::default(),
        }
    }

    /// Returns this follower, stopping when `stop` is set.
    pub(crate) fn stopping_with(self, stop: Arc<AtomicBool>) -> Self {
        Self { stop, ..self }
    }

    /// Returns this follower, starting again from its base when a root is not its checkpoint entry's.
    pub(crate) fn checking_roots(self) -> Self {
        Self { checks_roots: true, ..self }
    }

    /// Applies the commands the log holds past the last pass, and stores the state at each checkpoint entry that follows
    /// the last command applied. Returns the commands applied in all. A log that no longer holds the last command applied
    /// as it was makes the store forget its states, and so does a root that is not its entry's where the follower checks
    /// roots. The pass then starts again from the follower's base, which passes every false root.
    /// Error cases:
    /// - the log cannot be read or a line does not parse, as while its last line is still being written
    /// - the log does not hold the command before the base, a command is missing or does not apply, or a state does not
    ///   encode; after a command that does not apply, the next pass starts again from the base
    /// - the log changed again while the pass started again from the base
    pub(crate) fn pass(&mut self) -> anyhow::Result<u64> {
        match self.follow()? {
            Passed::Followed | Passed::Stopped => return Ok(self.applied()),
            Passed::Replaced => {
                warn!("the log was cut back or replaced under the replay dispute's states: they are stored again");
                // The false roots were the replaced log's.
                self.false_roots.clear();
            }
            Passed::WrongRoot(at) => {
                warn!(at, "the replay dispute's states reach another root than the log's checkpoint: stored again")
            }
        }
        self.states.clear();
        self.at = None;
        match self.follow()? {
            Passed::Followed | Passed::Stopped => Ok(self.applied()),
            // A pass from the base takes every root it does not reach as false, so it ends on no wrong root.
            Passed::Replaced | Passed::WrongRoot(_) => {
                bail!("the log changed again while the replay dispute's states followed it from their base")
            }
        }
    }

    /// Returns the commands applied.
    fn applied(&self) -> u64 {
        self.at.as_ref().map_or(0, |at| at.applied)
    }

    /// Runs one pass, and returns how it ended.
    fn follow(&mut self) -> anyhow::Result<Passed> {
        let generation = self.states.generation();
        // An engine that starts from the base in this pass holds only the commands the log holds now.
        let fresh = self.at.is_none();
        let at = match &mut self.at {
            Some(at) => at,
            None => {
                let (engine, prefix, logged, applied) = self.log.base(u64::MAX);
                self.at.insert(At { engine, prefix, logged, applied, last: None, stored: applied })
            }
        };
        if at.last.is_none()
            && let Some(before) = at.applied.checked_sub(1)
        {
            at.last = Some(command_at(&self.log, before)?);
        }
        let last = at.applied.checked_sub(1);
        let mut holds = last.is_none();
        let mut wrong = None;
        let (mut stopped, mut applying) = (false, false);
        let (states, stop, checks_roots, false_roots) =
            (&self.states, &self.stop, self.checks_roots, &mut self.false_roots);
        let read = self.log.read(last.unwrap_or(at.applied), |entry| match entry {
            // What owns the follower has stopped: the pass ends here, and keeps what it applied.
            LogEntry::Command(_) if stop.load(Ordering::Relaxed) => {
                stopped = true;
                Err(log::Stop.into())
            }
            LogEntry::Command(command) if Some(command.sequenced.seq) == last => {
                holds = Some(log::command_digest(&command)?) == at.last;
                if holds { Ok(()) } else { Err(log::Stop.into()) }
            }
            LogEntry::Command(command) if command.sequenced.seq < at.applied => Ok(()),
            LogEntry::Command(_) if !holds => Err(log::Stop.into()),
            LogEntry::Command(command) => {
                ensure!(
                    command.sequenced.seq == at.applied,
                    "the log skips from seq {} to {}",
                    at.applied,
                    command.sequenced.seq
                );
                let digest = log::command_digest(&command)?;
                applying = true;
                at.prefix = extend(&mut at.engine, &command, at.prefix)?;
                applying = false;
                at.logged = log::extend_command_prefix(at.logged, digest);
                at.last = Some(digest);
                at.applied += 1;
                Ok(())
            }
            LogEntry::Checkpoint(checkpoint) if checkpoint.seq + 1 == at.applied && at.applied > at.stored => {
                // The root drops the engine's record of the keys that changed, which no other read drains.
                let root = format!("{:#x}", B256::from(at.engine.state_root()));
                if checks_roots && root != checkpoint.root {
                    if !fresh && !false_roots.contains(&at.applied) {
                        wrong = Some(at.applied);
                        return Err(log::Stop.into());
                    }
                    if false_roots.insert(at.applied) {
                        warn!(
                            at = at.applied,
                            "a checkpoint's root is not the one the log reaches: no state stored there"
                        );
                    }
                    at.stored = at.applied;
                    return Ok(());
                }
                at.stored = at.applied;
                states.store(at.applied, &at.engine, (at.prefix, at.logged), generation)
            }
            _ => Ok(()),
        });
        if applying {
            self.at = None;
        }
        read?;
        Ok(match (stopped, holds, wrong) {
            (true, ..) => Passed::Stopped,
            (false, false, _) => Passed::Replaced,
            (false, true, Some(at)) => Passed::WrongRoot(at),
            (false, true, None) => Passed::Followed,
        })
    }

    /// Counts a pass's outcome. Returns whether a run of failed passes has just reached `QUIET_FAILURES`, which raises
    /// `replay_states_stalled`. A pass that follows after such a run resolves it.
    pub(crate) fn failed_enough(&mut self, passed: &anyhow::Result<u64>) -> bool {
        match passed {
            Ok(_) => {
                if self.failures >= QUIET_FAILURES {
                    info!(alert_resolved = "replay_states_stalled", "the replay dispute's states follow the log again");
                }
                self.failures = 0;
                false
            }
            Err(_) => {
                self.failures += 1;
                self.failures == QUIET_FAILURES
            }
        }
    }

    /// Follows the log for the process's life, a pass every `interval` on a blocking thread. A pass that fails is tried
    /// again at the next one, and a run of failed passes raises `replay_states_stalled`.
    pub(crate) async fn run(mut self, interval: Duration) -> anyhow::Result<()> {
        // The task's end, as at the process's stop, ends a pass under way.
        let _stopper = Stopper(self.stop.clone());
        loop {
            let passed = tokio::task::spawn_blocking(move || {
                let passed = self.pass();
                (self, passed)
            })
            .await;
            let Ok((follower, passed)) = passed else {
                bail!("the replay dispute's state follower panicked");
            };
            self = follower;
            let stalled = self.failed_enough(&passed);
            match passed {
                Err(e) if stalled => {
                    warn!(alert = "replay_states_stalled", "the replay dispute's states cannot follow the log: {e:#}")
                }
                Err(e) => debug!("a pass of the replay dispute's states failed: {e:#}"),
                Ok(applied) => debug!(applied, "the replay dispute's states follow the log"),
            }
            tokio::time::sleep(interval).await;
        }
    }
}

/// Returns the identity of the command at `seq` as `log`'s entry gives it.
/// Error cases:
/// - the log cannot be read, or holds no command at `seq`, as a log cut back below the follower's base
fn command_at(log: &LogClaims, seq: u64) -> anyhow::Result<[u8; 32]> {
    let mut found = None;
    log.read(seq, |entry| match entry {
        LogEntry::Command(command) if command.sequenced.seq == seq => {
            found = Some(log::command_digest(&command)?);
            Err(log::Stop.into())
        }
        LogEntry::Command(command) if command.sequenced.seq > seq => Err(log::Stop.into()),
        _ => Ok(()),
    })?;
    match found {
        Some(digest) => Ok(digest),
        None => bail!("the log holds no command at seq {seq}, the last before the replay dispute's states' base"),
    }
}
