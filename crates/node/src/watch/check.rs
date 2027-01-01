//! The watcher's judgments: whether a checkpoint the vault accepted, or a head the LogHeads contract holds,
//! is one its copy of the log holds too.
//!
//! A posting whose commands the copy has not reached waits. The wait ends with the range missing in two cases:
//!
//! - The copy's tip does not move for `log_grace`. An operator's heartbeats naming a head the copy lacks reset nothing.
//!   Only commands reaching the copy do.
//! - For a checkpoint, the copy receives commands too slowly to hold its seq in time.
//!
//! The second case needs a time by which the copy must hold the seq, which the caller gives. It is early enough for a
//! challenge to land inside the checkpoint's challenge window. The copy's pace is the number of commands it has
//! received since the wait began, divided by the time since then. Once the wait has lasted `log_grace`, a copy whose
//! pace does not take it to the seq by the given time is missing the range. After the given time, a copy that has not
//! reached the seq is missing the range at once, however long its wait has lasted.
//!
//! Without the second case, an operator could hold off the first one by streaming its log a command at a time. The
//! copy would then move at every poll but never reach the seq.
//!
//! The checks do not read the chain. The caller, `judge`, works out the time by which the copy must hold a checkpoint's
//! seq from the record that the vault's checkpoint store holds.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use engine_core::eip712::B256;

/// What a check of a posted checkpoint or head found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    /// The copy holds the same root, or link, at that seq.
    Matches,
    /// The copy has not reached the seq. It is still receiving commands in time, or has not waited `log_grace`.
    Waiting,
    /// The copy lacks the commands from `from` to `to`. When `slow` is false, the copy's tip has not moved toward the
    /// seq for `log_grace`. When `slow` is true, the copy is still receiving commands, but too slowly to hold the seq
    /// by the time the caller gave.
    Missing { from: u64, to: u64, slow: bool },
    /// The copy reaches the seq and holds another root, or link, or for a root none.
    Differs { held: Option<B256> },
    /// The copy has passed the seq and no longer retains what it would say there.
    Unretained,
}

/// What the copy shows at a seq.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shown {
    /// The state root, or the cumulative command prefix, after the command at the seq.
    Is(B256),
    /// The copy has not reached the seq, and will keep what a check needs when it does.
    Coming,
    /// The copy has passed the seq and holds nothing there.
    Gone,
}

/// The copy of the log as the checks read it.
pub(super) trait Held {
    /// The seq of the copy's last command.
    fn last_seq(&self) -> Option<u64>;

    /// The seq of the newest command the operator's last signed heartbeat names, if it sent one.
    fn operator_head(&self) -> Option<u64>;

    /// The state root after the command at `seq`, asked for when it is not reached yet.
    fn root_at(&mut self, seq: u64) -> Shown;

    /// The cumulative command prefix after the command at `seq`, asked for when it is not reached yet.
    fn link_at(&mut self, seq: u64) -> Shown;
}

/// What is judged: a checkpoint's root or a head's link at a seq.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Judged {
    Checkpoint(u64, B256),
    Head(u64, B256),
}

/// A posting's wait for the copy to reach its seq. Each field holds a time and the seq of the copy's last command at
/// that time.
#[derive(Clone, Copy, Debug)]
struct Wait {
    /// When the wait began. The copy's pace is measured from this time. The pace starts again from the present time
    /// when the copy's tip falls below the tip stored here, as when the copy is cut back and rebuilt.
    began: (Instant, Option<u64>),
    /// When the copy last received commands while the posting's seq was not past the head the operator's heartbeat
    /// reports. The `log_grace` of a stall counts from this time. Commands received while the seq is past that head
    /// leave this time unchanged, so heartbeats that name a short head cannot hold off a stall.
    moved: (Instant, Option<u64>),
}

/// The checks and the waits they hold open.
pub(super) struct Checks {
    grace: Duration,
    /// The wait of each posting that found the copy short of its commands.
    waiting: BTreeMap<Judged, Wait>,
}

impl Checks {
    /// Checks that page a missing range after `grace`.
    pub(super) fn new(grace: Duration) -> Self {
        Self { grace, waiting: BTreeMap::new() }
    }

    /// Judges `what` against `held`, at `now`, with no time by which the copy must hold its seq.
    pub(super) fn judge(&mut self, what: Judged, held: &mut impl Held, now: Instant) -> Verdict {
        self.judge_by(what, held, now, None)
    }

    /// Judges `what` against `held`, at `now`. When `reach_by` is given, a copy too slow to hold the seq by that time
    /// is missing the range, as the module's documentation describes.
    pub(super) fn judge_by(
        &mut self,
        what: Judged,
        held: &mut impl Held,
        now: Instant,
        reach_by: Option<Instant>,
    ) -> Verdict {
        let (seq, wanted, shown) = match what {
            Judged::Checkpoint(seq, root) => (seq, root, held.root_at(seq)),
            Judged::Head(seq, link) => (seq, link, held.link_at(seq)),
        };
        match shown {
            Shown::Is(found) => {
                self.waiting.remove(&what);
                if found == wanted { Verdict::Matches } else { Verdict::Differs { held: Some(found) } }
            }
            Shown::Gone => {
                self.waiting.remove(&what);
                match what {
                    Judged::Checkpoint(..) => Verdict::Differs { held: None },
                    Judged::Head(..) => Verdict::Unretained,
                }
            }
            Shown::Coming => {
                let tip = held.last_seq();
                let wait = self.waiting.entry(what).or_insert(Wait { began: (now, tip), moved: (now, tip) });
                if tip < wait.began.1 {
                    wait.began = (now, tip);
                }
                // A copy that took commands since the last judgment is catching up: its wait starts over, unless
                // the posting names a seq past the head the operator itself reports, which no catching up reaches.
                let past_the_operator = held.operator_head().is_some_and(|head| head < seq);
                if wait.moved.1 != tip && !past_the_operator {
                    wait.moved = (now, tip);
                }
                let from = tip.map_or(0, |tip| tip + 1);
                let stalled = now.duration_since(wait.moved.0) >= self.grace;
                // Past the given time, no pace takes the copy to the seq in time, so the copy is missing at once. This
                // holds for a wait that began late too, as after a restart.
                let slow = reach_by.is_some_and(|reach_by| {
                    now >= reach_by
                        || (now.duration_since(wait.began.0) >= self.grace
                            && !keeps_pace(wait.began, (now, tip), seq, reach_by))
                });
                if stalled || slow { Verdict::Missing { from, to: seq, slow: !stalled } } else { Verdict::Waiting }
            }
        }
    }

    /// Drops every wait that `keep` does not name.
    pub(super) fn retain(&mut self, keep: impl Fn(&Judged) -> bool) {
        self.waiting.retain(|what, _| keep(what));
    }
}

/// Returns the time by which the copy must hold a checkpoint's seq. The checkpoint was posted at `posted_at`, in
/// seconds of chain time. Its challenge window lasts `window` seconds. The time is `lead` before the window closes.
///
/// The poll lines the chain's times up with the watcher's monotonic clock. At `now`, the poll's agreed block had the
/// chain time `time`, in seconds. A time that has already passed is returned as `now`.
///
/// Returns `None` in two cases:
///
/// - The window is no longer than `lead`. No challenge can then be sure to land inside the window, so only a stall
///   makes the range missing. Only a development deployment has such a window.
/// - The time is too far ahead for the monotonic clock to hold. Only a window far past the store's limit of 12 hours
///   gives such a time.
pub(super) fn reach_by(posted_at: u64, window: u64, lead: Duration, (now, time): (Instant, u64)) -> Option<Instant> {
    let room = window.checked_sub(whole_secs(lead)).filter(|room| *room > 0)?;
    let deadline = posted_at.saturating_add(room);
    now.checked_add(Duration::from_secs(deadline.saturating_sub(time)))
}

/// Returns `duration` in whole seconds, a fraction of a second counting as the next whole second. A lead rounded this
/// way brings the time by which the copy must hold a seq no later than the lead asks.
pub(super) fn whole_secs(duration: Duration) -> u64 {
    duration.as_secs() + u64::from(duration.subsec_nanos() > 0)
}

/// Returns whether the copy, at the pace it has kept since `began`, holds `seq` by `reach_by`. The pace is the number
/// of commands the copy has received since `began`, divided by the time since then. The copy keeps pace when, at that
/// pace, the commands it still lacks take no longer than the time left. The comparison multiplies rather than divides.
/// A copy that has received nothing therefore keeps pace only while it lacks nothing, or while no time has passed.
fn keeps_pace(began: (Instant, Option<u64>), (now, tip): (Instant, Option<u64>), seq: u64, reach_by: Instant) -> bool {
    let held = |tip: Option<u64>| tip.map_or(0, |tip| u128::from(tip) + 1);
    let lacking = (u128::from(seq) + 1).saturating_sub(held(tip));
    let taken = held(tip).saturating_sub(held(began.1));
    let elapsed = now.saturating_duration_since(began.0).as_millis();
    let left = reach_by.saturating_duration_since(now).as_millis();
    lacking.saturating_mul(elapsed) <= taken.saturating_mul(left)
}
