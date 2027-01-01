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
//! follower that has just started from its base takes each root it does not reach as false. It raises Critical
//! `replay_states_log_changed` once for each, and follows on past it, storing no state there.
//!
//! The base is the host's file too. On the trading server it is a daily snapshot; on the watcher it is a state the
//! follower stored before. A base is false when the log's next command does not apply to it, or, on a follower that
//! checks roots, when its replay misses the root of the first checkpoint entry past it. The follower refuses it, so
//! games refuse it too, and starts again from an older base. A false base pages nothing, as the daily snapshots include
//! those of a history the log was cut back from, which miss honestly. A base that the log does not reach is not false:
//! the follower starts again from an older base for that start, and refuses nothing.
//!
//! A log cut back under the follower pages nothing, as the node cuts its own log too: a member cuts a failed
//! operator's provisional tail, and a promotion cuts its copy.
//!
//! A store with an interval cap also has a state stored at each place a rebuilt link may stand: a whole number of caps
//! after the last checkpoint entry the follower passed, or after the log's start before one, and after a base that
//! stands at a checkpoint entry. The log holds a link after the commands since its seq, so the state there is gone by
//! the time the follower reads it. A game over a link then replays from the link before it, as a game over a
//! checkpoint entry replays from its parent, and not from the checkpoint entry its run of links extends. The state is
//! stored right before the next command applies, so a checkpoint entry that stands there is checked first, as every
//! checkpoint entry is.
//!
//! A command whose apply succeeds but whose identity then cannot be computed leaves the engine past what the follower
//! counts, so the next pass starts again from the base. A pass that stops because what owns the follower stopped
//! keeps its engine and the stored states.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use engine_core::Engine;
use engine_core::eip712::B256;
use tracing::{debug, error, info, warn};

use crate::dispute::claims::{LogClaims, extended};
use crate::dispute::states::States;
use crate::log::{self, LogEntry};

/// How many failed passes in a row a follower takes before it raises `replay_states_stalled`: ten, about 50 seconds at
/// a pass every 5 seconds. A pass fails now and then while the log's last line is still being written, which the
/// next pass reads whole, so one failure raises nothing.
const QUIET_FAILURES: u32 = 10;

/// Where a follower stands: its engine after `applied` commands, and the prefixes there.
struct At {
    engine: Engine,
    prefix: [u8; 32],
    logged: [u8; 32],
    applied: u64,
    /// The identity of the last command applied, as the log's entry gives it. On the first pass from a base, the
    /// follower reads the base's last command from the log.
    last: Option<[u8; 32]>,
    /// The position of the last checkpoint entry the follower stored a state at. A pass that reads that entry again
    /// encodes nothing.
    stored: u64,
    /// The commands the base the engine started from holds.
    base: u64,
    /// Whether the follower has checked a checkpoint entry's root since the base, over this pass and those before it.
    checked: bool,
    /// The seq of the last checkpoint entry passed, or of the base's checkpoint; none while the log's first links
    /// are counted from its start. The places a link may stand are counted from it.
    anchor: Option<u64>,
    /// The position a link may stand at, whose state is stored before the next command applies.
    boundary: Option<u64>,
}

/// How a pass ended.
enum Passed {
    /// The log holds what the follower applied.
    Followed,
    /// The log no longer holds the last command applied as it was.
    Replaced,
    /// The root at a checkpoint entry is not the entry's.
    WrongRoot(u64),
    /// The base, at the position named, does not reach the root of the first checkpoint entry past it, or the log's next
    /// command does not apply to it.
    WrongBase(u64),
    /// The log does not reach the base at the position named, as a copy still being taken, or one cut back below a daily
    /// snapshot. The base is not false, so nothing refuses it.
    Unreached(u64),
    /// What owns the follower stopped.
    Stopped,
}

/// A follower of one log, storing its states in a store the games share.
pub(crate) struct Follower {
    log: LogClaims,
    states: Arc<States>,
    at: Option<At>,
    failures: u32,
    /// Whether a pass has followed in this process. The first one resolves `replay_states_stalled`, which a restart
    /// may have left open.
    followed: bool,
    /// Whether a root that is not a checkpoint entry's starts the follower again.
    checks_roots: bool,
    /// The checkpoint store's interval cap, which places the links a rebuild takes, or none for a store with no cap.
    link_cap: Option<u64>,
    /// The positions of checkpoint entries whose roots a replay from the follower's base does not reach. Those roots
    /// are false, and the follower follows on past them.
    false_roots: BTreeSet<u64>,
    /// The position of a base found false, so the next start takes an older one.
    below: Option<u64>,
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
            followed: false,
            checks_roots: false,
            link_cap: None,
            false_roots: BTreeSet::new(),
            below: None,
            stop: Arc::default(),
        }
    }

    /// Returns this follower, stopping when `stop` is set.
    pub(crate) fn stopping_with(self, stop: Arc<AtomicBool>) -> Self {
        Self { stop, ..self }
    }

    /// Returns this follower, storing the state where a link may stand, at each whole `cap` commands after a checkpoint
    /// entry. A cap of none or zero stores none.
    pub(crate) fn with_link_cap(self, cap: Option<u64>) -> Self {
        Self { link_cap: cap.filter(|cap| *cap > 0), ..self }
    }

    /// Returns this follower, starting again from its base when a root is not its checkpoint entry's.
    pub(crate) fn checking_roots(self) -> Self {
        Self { checks_roots: true, ..self }
    }

    /// Applies the commands the log holds past the last pass. Stores the state at each checkpoint entry that follows the
    /// last command applied. Returns the commands applied in all.
    ///
    /// The store forgets its states when the log no longer holds the last command applied as it was. It also forgets
    /// them when the follower checks roots and a root is not its entry's. Either way the pass starts again from the
    /// follower's base, and that pass follows on past every false root. A base that the log does not reach, that
    /// misses the first checkpoint past it, or whose next command does not apply, gives way to an older one.
    /// Error cases:
    /// - the log cannot be read or a line does not parse, as while its last line is still being written
    /// - a command is missing, or a state does not encode
    /// - a command does not apply to the empty engine, or once a root was checked since the base
    /// - after a command whose identity cannot be computed once it applied, the next pass starts again from the base
    /// - the log changed again while the pass started again from the base
    pub(crate) fn pass(&mut self) -> anyhow::Result<u64> {
        let mut again = false;
        loop {
            match self.follow()? {
                Passed::Followed | Passed::Stopped => return Ok(self.applied()),
                // Each false base found takes an older one, down to the log's first command, so this ends. A false base
                // pages nothing: the snapshots include those of a history the log was cut back from, which miss honestly.
                // A log that does not reach a base is no proof against it, so the base is skipped for this start only.
                Passed::Unreached(at) => {
                    debug!(at, "the log does not reach a replay dispute base: following from an older one");
                    self.below = Some(at);
                    self.at = None;
                    continue;
                }
                Passed::WrongBase(at) => {
                    warn!(at, "a replay dispute base is false: following from an older one");
                    // Games refuse it too.
                    self.states.refuse(at);
                    self.below = Some(at);
                    self.at = None;
                    continue;
                }
                // A pass from the base takes every root it does not reach as false, so it ends on no wrong root.
                Passed::Replaced | Passed::WrongRoot(_) if again => {
                    bail!("the log changed again while the replay dispute's states followed it from their base")
                }
                // The node cuts its own log back too, as a member cuts a failed operator's provisional tail or a
                // promotion cuts its copy, so a cut alone pages nothing. A root the log does not reach does.
                Passed::Replaced => {
                    warn!("the log was cut back or replaced under the replay dispute's states: they are stored again");
                    // The false roots were the replaced log's.
                    self.false_roots.clear();
                }
                Passed::WrongRoot(at) => error!(
                    alert = "replay_states_log_changed",
                    at, "the replay dispute's states reach another root than the log's checkpoint: stored again"
                ),
            }
            self.states.clear();
            self.at = None;
            again = true;
        }
    }

    /// Returns the commands applied.
    fn applied(&self) -> u64 {
        self.at.as_ref().map_or(0, |at| at.applied)
    }

    /// Runs one pass, and returns how it ended.
    fn follow(&mut self) -> anyhow::Result<Passed> {
        let _replaying = self.states.replaying();
        let generation = self.states.generation();
        // An engine that starts from the base in this pass holds only the commands the log holds now.
        let fresh = self.at.is_none();
        let at = match &mut self.at {
            Some(at) => at,
            None => {
                // Past a false base at `below`, the newest base before it.
                let (engine, prefix, logged, applied) = self.log.base(self.below.take().map_or(u64::MAX, |at| at - 1));
                // A base after the log's first command stands at a checkpoint entry, or at a place a link may stand.
                let anchor = applied.checked_sub(1);
                let start = At {
                    engine,
                    prefix,
                    logged,
                    applied,
                    last: None,
                    stored: applied,
                    base: applied,
                    checked: false,
                    anchor,
                    boundary: None,
                };
                self.at.insert(start)
            }
        };
        let base = at.base;
        if at.last.is_none()
            && let Some(before) = at.applied.checked_sub(1)
        {
            // A log that does not reach the base, as one cut back below a snapshot or one still being taken, gives
            // way to an older base for this start.
            let Some(digest) = command_at(&self.log, before)? else {
                debug!(base, "the log holds no command at seq {before}, the last before the base");
                return Ok(Passed::Unreached(base));
            };
            at.last = Some(digest);
        }
        let last = at.applied.checked_sub(1);
        let mut holds = last.is_none();
        let (mut wrong, mut wrong_base) = (None, false);
        let (mut stopped, mut applying) = (false, false);
        let (states, stop, checks_roots, false_roots) =
            (&self.states, &self.stop, self.checks_roots, &mut self.false_roots);
        let link_cap = self.link_cap;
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
                // The state where a link may stand is stored before the command after it, unless a checkpoint entry
                // there took its place. The root drops the engine's record of the keys that changed, as a checkpoint
                // entry's does.
                if at.boundary.take() == Some(at.applied) {
                    at.engine.state_root();
                    states.store(at.applied, &at.engine, (at.prefix, at.logged), generation)?;
                }
                // An apply that fails changes nothing, but once it succeeds the engine stands past the command. One that
                // fails before any root was checked since a base is the base's: no history the log holds leads to it.
                let events = match at.engine.apply(&command.sequenced) {
                    Ok(events) => events,
                    Err(e) if !at.checked && base > 0 => {
                        warn!(
                            base,
                            seq = command.sequenced.seq,
                            "the log's next command does not apply to the base: {e}"
                        );
                        wrong_base = true;
                        return Err(log::Stop.into());
                    }
                    Err(e) => return Err(e).with_context(|| format!("seq {}", command.sequenced.seq)),
                };
                applying = true;
                at.prefix = extended(&command, events, at.prefix)?;
                applying = false;
                at.logged = log::extend_command_prefix(at.logged, digest);
                at.last = Some(digest);
                at.applied += 1;
                // The commands since the last checkpoint entry, or since the log's start, reach a whole cap.
                let since = at.anchor.map_or(Some(at.applied), |anchor| at.applied.checked_sub(anchor + 1));
                at.boundary =
                    link_cap.zip(since).filter(|(cap, since)| *since > 0 && since % cap == 0).map(|_| at.applied);
                Ok(())
            }
            // A checkpoint entry passed again starts the count of the places a link may stand as well.
            LogEntry::Checkpoint(checkpoint) if checkpoint.seq + 1 == at.applied && at.applied <= at.stored => {
                (at.anchor, at.boundary) = (Some(checkpoint.seq), None);
                Ok(())
            }
            LogEntry::Checkpoint(checkpoint) if checkpoint.seq + 1 == at.applied && at.applied > at.stored => {
                (at.anchor, at.boundary) = (Some(checkpoint.seq), None);
                // The root drops the engine's record of the keys that changed, which no other read drains.
                let root = format!("{:#x}", B256::from(at.engine.state_root()));
                let first = checks_roots && !std::mem::replace(&mut at.checked, true);
                if checks_roots && root != checkpoint.root {
                    if false_roots.contains(&at.applied) {
                        at.stored = at.applied;
                        return Ok(());
                    }
                    if first && base > 0 {
                        wrong_base = true;
                        return Err(log::Stop.into());
                    }
                    if !fresh {
                        wrong = Some(at.applied);
                        return Err(log::Stop.into());
                    }
                    if false_roots.insert(at.applied) {
                        error!(
                            alert = "replay_states_log_changed",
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
        if wrong_base {
            return Ok(Passed::WrongBase(base));
        }
        Ok(match (stopped, holds, wrong) {
            (true, ..) => Passed::Stopped,
            (false, false, _) => Passed::Replaced,
            (false, true, Some(at)) => Passed::WrongRoot(at),
            (false, true, None) => Passed::Followed,
        })
    }

    /// Counts a pass's outcome. Returns whether a run of failed passes has just reached `QUIET_FAILURES`, which raises
    /// `replay_states_stalled`. A process's first pass that follows resolves it too, as a restart keeps an open page. The router drops a
    /// resolve with no open episode.
    pub(crate) fn failed_enough(&mut self, passed: &anyhow::Result<u64>) -> bool {
        match passed {
            Ok(_) => {
                if self.failures >= QUIET_FAILURES || !self.followed {
                    info!(alert_resolved = "replay_states_stalled", "the replay dispute's states follow the log again");
                }
                self.failures = 0;
                self.followed = true;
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

/// Returns the identity of the command at `seq` as `log`'s entry gives it, or nothing when the log holds no command
/// there, as a log cut back below the follower's base.
/// Error cases:
/// - the log cannot be read
fn command_at(log: &LogClaims, seq: u64) -> anyhow::Result<Option<[u8; 32]>> {
    let mut found = None;
    log.read(seq, |entry| match entry {
        LogEntry::Command(command) if command.sequenced.seq == seq => {
            found = Some(log::command_digest(&command)?);
            Err(log::Stop.into())
        }
        LogEntry::Command(command) if command.sequenced.seq > seq => Err(log::Stop.into()),
        _ => Ok(()),
    })?;
    Ok(found)
}

#[cfg(test)]
mod stalled_tests {
    use std::path::Path;

    use super::*;
    use crate::test_support::capture_alerts_and_resolutions;

    /// Runs `passes` through a new follower, and returns whether each raised the alert and how many resolved it.
    fn run(passes: &[bool]) -> (Vec<bool>, usize) {
        let (_guard, _alerts, mut resolved) = capture_alerts_and_resolutions();
        let mut follower = Follower::new(LogClaims::new(Path::new("none")), Arc::new(States::new(1)));
        let raised = passes
            .iter()
            .map(|&ok| follower.failed_enough(&if ok { Ok(0) } else { Err(anyhow::anyhow!("failed")) }))
            .collect();
        let mut resolutions = 0;
        while resolved.try_recv().is_ok() {
            resolutions += 1;
        }
        (raised, resolutions)
    }

    /// Ten failed passes in a row raise the alert once, and the next pass that follows resolves it once.
    #[test]
    fn ten_failures_raise_the_alert_and_the_next_good_pass_resolves_it() {
        let mut passes = vec![true];
        passes.extend([false; 10]);
        passes.extend([true, true]);
        let (raised, resolutions) = run(&passes);
        assert_eq!(raised.iter().filter(|raised| **raised).count(), 1);
        assert!(raised[10], "raised at the tenth failure");
        assert_eq!(resolutions, 2, "the first pass of the process and the first after the run");
    }

    /// A restarted process's first good pass resolves an alert the last process left open, though it failed none.
    #[test]
    fn a_new_process_resolves_on_its_first_good_pass_only() {
        assert_eq!(run(&[true, true, true]).1, 1);
        assert_eq!(run(&[false, true]).1, 1);
    }
}
