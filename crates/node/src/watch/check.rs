//! The watcher's judgments: whether a checkpoint the vault accepted, or a head the LogHeads contract holds,
//! is one its copy of the log holds too. A posting whose commands the copy has not reached waits, and the wait
//! counts toward `log_grace` for as long as the copy's tip does not move: an operator's heartbeats naming a head
//! the copy lacks reset nothing, only commands reaching the copy do.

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
    /// The copy's tip has not moved toward the seq for `log_grace`.
    Missing { from: u64, to: u64 },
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

    /// Whether a rebuilt link may stand at `seq`, which the log holds after the commands since its seq: a whole number
    /// of the store's caps after a checkpoint or link the copy holds. With the cap unknown, any seq.
    fn may_hold_link(&self, _seq: u64) -> bool {
        true
    }
}

/// What is judged: a checkpoint's root or a head's link at a seq.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Judged {
    Checkpoint(u64, B256),
    Head(u64, B256),
}

/// The checks and the waits they hold open.
pub(super) struct Checks {
    grace: Duration,
    /// When each posting first found the copy short of its commands at its present tip.
    waiting: BTreeMap<Judged, (Instant, Option<u64>)>,
    /// Each posting that waits for a link entry (`HeadWait`). A rebuilt link stands in the log after the commands since
    /// its seq, and the operator logged it before posting it.
    passed: BTreeMap<Judged, HeadWait>,
}

/// The longest a posting at a seq where a link may stand waits for the copy to pass the operator's heads. It is fifteen
/// minutes from the posting's first judgment, whatever heads the operator names and whatever the configured grace.
/// Heads are the operator's own word. A false checkpoint's signer could name a head the copy never reaches while it
/// streams commands, which would keep the grace from running. Fifteen minutes leaves most of the hour-long challenge
/// window for the dispute.
pub(super) const LINK_WAIT_CEILING: Duration = Duration::from_secs(15 * 60);

/// A posting's wait for the copy to pass a head the operator named after the posting was first judged.
struct HeadWait {
    /// When the posting was first judged, from which the wait lasts at most `LINK_WAIT_CEILING`.
    started: Instant,
    /// The head the operator's last heartbeat named when the posting was first judged, which may predate the link.
    first: Option<u64>,
    /// The first head named after that. The operator named it after it logged the link.
    target: Option<u64>,
    /// When the grace started, and the copy's tip then. The grace runs from when the copy passed `first`. Until then,
    /// it starts over whenever the copy's tip moves, since the copy is still catching up toward the link. A watcher can
    /// judge a posting before the stream's first heartbeat names a head. The first head named then sets both `first`
    /// and `target`. The operator named that head after the posting was first judged.
    since: Instant,
    tip: Option<u64>,
    /// Whether the copy has passed `first`.
    past_first: bool,
    /// Whether the wait has ended. An ended wait stays ended, so the posting's verdict does not flip back.
    over: bool,
}

impl Checks {
    /// Checks that page a missing range after `grace`.
    pub(super) fn new(grace: Duration) -> Self {
        Self { grace, waiting: BTreeMap::new(), passed: BTreeMap::new() }
    }

    /// Judges `what` against `held`, at `now`.
    pub(super) fn judge(&mut self, what: Judged, held: &mut impl Held, now: Instant) -> Verdict {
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
                // A rebuilt link stands after the commands that follow its seq, so a copy that holds the head's command
                // may still lack the link after it.
                if let Judged::Checkpoint(seq, _) = what
                    && held.may_hold_link(seq)
                    && let Some(waiting) = self.wait_for_head(what, held, now)
                {
                    return waiting;
                }
                self.waiting.remove(&what);
                match what {
                    Judged::Checkpoint(..) => Verdict::Differs { held: None },
                    Judged::Head(..) => Verdict::Unretained,
                }
            }
            Shown::Coming => {
                let tip = held.last_seq();
                let waited = self.waiting.entry(what).or_insert((now, tip));
                // A copy that took commands since the last judgment is catching up: its wait starts over, unless
                // the posting names a seq past the head the operator itself reports, which no catching up reaches.
                let past_the_operator = held.operator_head().is_some_and(|head| head < seq);
                if waited.1 != tip && !past_the_operator {
                    *waited = (now, tip);
                }
                if now.duration_since(waited.0) >= self.grace {
                    Verdict::Missing { from: held.last_seq().map_or(0, |tip| tip + 1), to: seq }
                } else {
                    Verdict::Waiting
                }
            }
        }
    }

    /// `Waiting` while the copy has still to pass a head the operator named after `what` was first judged, as the
    /// head it named before may predate the link. `None` once the copy is past such a head, once the grace has run
    /// out (`HeadWait::since`), or once `LINK_WAIT_CEILING` has passed since the first judgment, whatever heads the
    /// operator named or did not. The copy has passed the posting's seq, and the posting is then judged on what the
    /// copy holds. The wait ends once for each posting.
    pub(super) fn wait_for_head(&mut self, what: Judged, held: &impl Held, now: Instant) -> Option<Verdict> {
        let (tip, head) = (held.last_seq(), held.operator_head());
        let past = |first: Option<u64>| first.zip(tip).is_some_and(|(first, tip)| tip > first);
        let wait = self.passed.entry(what).or_insert(HeadWait {
            started: now,
            first: head,
            target: None,
            since: now,
            tip,
            past_first: past(head),
            over: false,
        });
        // The first head named after a first judgment that knew none is one the operator named after the posting.
        if wait.first.is_none() && head.is_some() {
            (wait.first, wait.target) = (head, head);
        }
        if wait.target.is_none() && head.is_some_and(|head| wait.first.is_none_or(|first| head > first)) {
            wait.target = head;
        }
        if !wait.past_first && (past(wait.first) || wait.tip != tip) {
            (wait.since, wait.tip, wait.past_first) = (now, tip, past(wait.first));
        }
        let passed = wait.target.zip(tip).is_some_and(|(target, tip)| tip > target);
        let ceiling = now.duration_since(wait.started) >= LINK_WAIT_CEILING;
        wait.over |= passed || ceiling || now.duration_since(wait.since) >= self.grace;
        (!wait.over).then_some(Verdict::Waiting)
    }

    /// Drops every wait that `keep` does not name.
    pub(super) fn retain(&mut self, keep: impl Fn(&Judged) -> bool) {
        self.waiting.retain(|what, _| keep(what));
        self.passed.retain(|what, _| keep(what));
    }
}
