//! The watcher's judgments: whether a checkpoint the vault accepted, or a head the LogHeads contract holds,
//! is one its copy of the log holds too.
//!
//! A posting whose commands the copy has not reached waits. The wait ends with the range missing in two cases:
//!
//! - The copy's tip does not move for `log_grace`. An operator's heartbeats naming a head the copy lacks reset nothing.
//!   Only commands reaching the copy do.
//! - For a checkpoint, the copy moves too slowly to hold its seq in time. The caller gives the time by which the copy
//!   must hold the seq, early enough that a challenge can still go out inside the checkpoint's challenge window. The
//!   copy's pace is the number of commands it has taken since the wait began, divided by the time since then. Once the
//!   wait has lasted `log_grace`, a copy whose pace does not take it to the seq by that time is missing the range.
//!
//! Without the second rule, an operator could hold off the first one by streaming its log a command at a time, so that
//! the copy moves at every poll but never reaches the seq. Once the time the caller gives has passed, no pace takes the
//! copy to the seq in time. A posting the copy has not reached is then always missing.
//!
//! The checks do not read the chain. The caller, `judge`, works out the time by which the copy must hold a checkpoint's
//! seq from what the vault's checkpoint store keeps.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use engine_core::eip712::B256;

/// What a check of a posted checkpoint or head found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    /// The copy holds the same root, or link, at that seq.
    Matches,
    /// The copy has not reached the seq, and is still taking commands or has not waited `log_grace`.
    Waiting,
    /// The copy lacks the commands from `from` to `to`. When `slow` is false, the copy's tip has not moved toward the
    /// seq for `log_grace`. When `slow` is true, the copy is still taking commands, but too slowly to hold the seq by
    /// the time the caller gave.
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

/// A posting's wait for the copy to reach its seq. Each field holds a time and the seq of the copy's last command then.
#[derive(Clone, Copy, Debug)]
struct Wait {
    /// When the wait began, the start of the pace the copy is judged at. A copy whose tip falls below this tip, as when
    /// it is cut back and rebuilt, starts its pace again from there.
    began: (Instant, Option<u64>),
    /// When the wait last started over because the copy took commands, which the `log_grace` of a stall counts from.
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

    /// Judges `what` against `held`, at `now`. When `reach_by` is given, a copy that the wait finds too slow to hold
    /// the seq by that time is missing the range, as the module's documentation describes.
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
                let slow = reach_by.is_some_and(|reach_by| {
                    now.duration_since(wait.began.0) >= self.grace && !keeps_pace(wait.began, (now, tip), seq, reach_by)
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

/// Returns the time by which the copy must hold a checkpoint's seq. The checkpoint was posted at `posted_at` and its
/// challenge window lasts `window`, both in seconds of chain time. The time is `lead` before the window closes.
///
/// The chain's times and the watcher's monotonic clock are lined up by the poll. At `now`, the poll's agreed block has
/// the chain time `time`, in seconds. A time that has already passed is returned as `now`.
///
/// Returns `None` in two cases:
///
/// - The window is no longer than `lead`. No challenge can then be sure to land inside the window, so only a stall
///   makes the range missing. Only a development deployment has such a window.
/// - The time is too far ahead for the monotonic clock to hold. Only a window far past the store's limit of 12 hours
///   gives such a time.
pub(super) fn reach_by(posted_at: u64, window: u64, lead: Duration, (now, time): (Instant, u64)) -> Option<Instant> {
    // A lead with a fraction of a second counts as the next whole second, so the time comes no later than it should.
    let lead = lead.as_secs() + u64::from(lead.subsec_nanos() > 0);
    let room = window.checked_sub(lead).filter(|room| *room > 0)?;
    let deadline = posted_at.saturating_add(room);
    now.checked_add(Duration::from_secs(deadline.saturating_sub(time)))
}

/// Returns whether the copy, at the pace it has kept since `began`, holds `seq` by `reach_by`. The pace is the number of
/// commands it has taken since `began`, divided by the time since then. The copy keeps pace when the commands it still lacks
/// take no longer than the time left at that pace. The comparison multiplies rather than divides, so a copy that has
/// taken nothing keeps pace only while it lacks nothing or no time has passed.
fn keeps_pace(began: (Instant, Option<u64>), (now, tip): (Instant, Option<u64>), seq: u64, reach_by: Instant) -> bool {
    let held = |tip: Option<u64>| tip.map_or(0, |tip| u128::from(tip) + 1);
    let lacking = (u128::from(seq) + 1).saturating_sub(held(tip));
    let taken = held(tip).saturating_sub(held(began.1));
    let elapsed = now.saturating_duration_since(began.0).as_millis();
    let left = reach_by.saturating_duration_since(now).as_millis();
    lacking.saturating_mul(elapsed) <= taken.saturating_mul(left)
}
