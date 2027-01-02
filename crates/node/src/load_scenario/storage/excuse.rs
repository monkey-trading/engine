//! Decides which breaches of a window the runner's storage explains (`decide`), and which windows it excuses (`excuse`)
//! and covers (`covered`). A stall that the probe saw the storage make explains a breach through the log's holds. For
//! the order median and tails, a slow pace explains a breach through the node's own median and tails, and through the
//! node's time outside the disk's stages (`metrics::stages`). For a tail, the longest hold of any of the log's syncs
//! explains it in a window where the node wrote no more than a passing run. `judge` also holds the node's own time to the
//! bar before it excuses an order median by any rule.

use std::time::Duration;

use super::{Block, Pace, STALLED, Storage, on_its_own};
use crate::load_scenario::Window;
use crate::load_scenario::report::{Breach, Histogram};
use crate::load_scenario::syncs::Held;

/// The budgets a stall of the storage holds: an order's fill and a stream frame leave only once the
/// log's sync is done.
const HELD_BY_THE_SYNC: [&str; 2] = ["order_to_fill_us", "stream_lag_ms"];
/// The host's storage wait for each I/O from which a window's disks served it slowly (`Pace::slow`): over twice the
/// most any window that broke no budget waited in 62 passing runs, 0.185 ms, and under half the least of the windows
/// that broke the order median on slow disks, 1.15 ms.
const SLOW_IO: Duration = Duration::from_micros(500);
/// The most bytes the node may write for each command it sequenced in a window whose pace is slow (`Pace::slow`): the
/// most any window of 23 passing runs wrote, 3,303, rounded up. The windows that broke the order median on slow disks
/// wrote 1,383 to 2,274, so the node wrote no more there, and a node writing more than a passing run is not excused.
const NODE_BYTES_PER_COMMAND: f64 = 3_400.0;
/// The most bytes the node may write for each command in a window whose tail the log's longest sync may excuse
/// (`Pace::quiet`): the most any ten-times window of three runs on 2027-01-01 wrote, 3,525, rounded up. A ten-times
/// window writes more for each command than a launch-flow one, 3,465 in a window whose disks waited 0.07 ms for each
/// I/O, so the bound of a slow pace would refuse a healthy window.
const SYNC_NODE_BYTES_PER_COMMAND: f64 = 3_700.0;

/// What a window's slow pace (`Pace::slow`) may excuse its order median by: the median hold of every sync of the log
/// over the window's time, `hold`, and either the generator's median lateness in handing its orders out, `lateness`, or
/// the client's whole time outside the node, judged by the node's own time, from admission to reply, for every market
/// order that filled, `node` (`engine_api_market_order_seconds`), which includes the hold. Those orders are the ones
/// the bar holds and the cold, lapsing and queued traders' it leaves out, whose waits for the screening source can
/// only raise the node's median, and a fresh trader's order that waited for the source counts in both. The node's own
/// time is still held to the bar.
///
/// The field `own` holds the time of the same orders outside the log's sync and the wait for the log, the two stages
/// that a slow disk lengthens (`metrics::stages`). When `own` is within the bar, the time above the bar is time in those
/// two stages. The window is never excused when `own` is over the bar, whichever rule would otherwise excuse it.
///
/// In a window whose storage also stalled on its own, the slow pace may excuse an order tail by the same rule: the
/// node's own tail at the tail's quantile must stand within the bar and the longest hold of the log's syncs through the
/// stalls, as the client's tail must for the stall alone to excuse it (`explained`). So the time outside the node is
/// what it excuses at the tail too.
#[derive(Clone, Debug, Default)]
pub(in crate::load_scenario) struct Slow {
    pub hold: Duration,
    pub lateness: Duration,
    pub node: Histogram,
    pub own: Histogram,
}

/// Why the runner's storage excuses a window, and whether a stall it made on its own explains any of its breaches,
/// so the stall, straddling the window's edge, may hold its neighbours' tails too (`covered`).
#[derive(Clone, Debug, PartialEq)]
pub(in crate::load_scenario) struct Excuse {
    pub reason: String,
    pub stalled: bool,
}

/// What explains one breach of a window (`decide`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::load_scenario) enum Rule {
    /// A stall the probe saw the storage make on its own, through the log's holds (`explained`).
    Stall,
    /// A tail within the longest hold of any of the log's syncs (`synced`), in a window the node wrote no more in than
    /// a passing run (`Pace::quiet`), with no stall the probe saw.
    Sync,
    /// The window's slow pace, through the log's median hold and the generator's lateness (`Slow::bound_us`).
    Lateness,
    /// The window's slow pace, through the node's own median (`Slow::node_bound_us`), or for an order tail in a window
    /// whose storage stalled, through the node's own tail (`Slow::node_tail_within`).
    Node,
    /// The window's slow pace, through the time outside the disk's stages (`Slow::own_within`), which stands within the
    /// bar while the node's whole median does not.
    Stages,
    /// Neither.
    Unexplained,
}

impl Pace {
    /// Whether the node wrote no more for each command than in a passing run at ten times launch flow,
    /// `SYNC_NODE_BYTES_PER_COMMAND`, so a sync of the log that ran long did so on the storage's time and not on the
    /// node's own writes.
    pub(in crate::load_scenario) fn quiet(&self) -> bool {
        self.bytes_per_command.is_some_and(|bytes| bytes <= SYNC_NODE_BYTES_PER_COMMAND)
    }

    /// Whether the window's disks served each I/O slowly, `SLOW_IO` or more, while the node wrote no more for each command than in a passing run, `NODE_BYTES_PER_COMMAND`: the storage,
    /// not the node, set the window's pace.
    pub(in crate::load_scenario) fn slow(&self) -> bool {
        self.io_wait_per_io.is_some_and(|wait| wait >= SLOW_IO)
            && self.bytes_per_command.is_some_and(|bytes| bytes <= NODE_BYTES_PER_COMMAND)
    }
}

impl Slow {
    /// The most an order median of `bar` microseconds may stand at to be excused by the generator's lateness: the bar,
    /// the log's median hold and the lateness.
    pub(in crate::load_scenario) fn bound_us(&self, bar: f64) -> f64 {
        bar + (self.hold + self.lateness).as_micros() as f64
    }

    /// The most the node's own median may stand at, in microseconds, for an order median of `bar` microseconds to be
    /// excused: the bar and the log's median hold.
    pub(in crate::load_scenario) fn node_bound_us(&self, bar: f64) -> f64 {
        bar + self.hold.as_micros() as f64
    }

    /// Whether at least half the node's timed market orders replied within `node_bound_us`, read at the highest
    /// bucket bound at or below it, so no interpolation within a bucket decides it.
    fn node_within(&self, bar: f64) -> bool {
        self.node.surely_within(0.5, self.node_bound_us(bar) / 1e6)
    }

    /// Returns whether at least half the timed market orders spent no more than `bar` microseconds outside the disk's
    /// stages. It reads the bucket bound at or below the bar, as `node_within` does, and is false with no order timed.
    fn own_within(&self, bar: f64) -> bool {
        self.own.surely_within(0.5, bar / 1e6)
    }

    /// Whether at least the `share` of the node's timed market orders replied within a tail's `bar` and the log's
    /// `longest` hold through the storage's stalls, both in microseconds, read as `node_within` reads the median.
    fn node_tail_within(&self, share: f64, bar: f64, longest: Duration) -> bool {
        self.node.surely_within(share, (bar + longest.as_micros() as f64) / 1e6)
    }
}

impl Rule {
    /// The rule's name in a window's `LOAD` line.
    fn name(self) -> &'static str {
        match self {
            Rule::Stall => "stall",
            Rule::Sync => "sync",
            Rule::Lateness => "lateness",
            Rule::Node => "node",
            Rule::Stages => "stages",
            Rule::Unexplained => "none",
        }
    }
}

/// Returns the rules that explain each of `breaches` and why the storage excuses the window, if it does (`decide` and
/// `excuse`). The window's own time, `own`, is the time of its market orders outside the disk's stages. When any order
/// was timed and the median of that time stands over the bar, no rule excuses an order median, the stall's included,
/// since the node's own work broke the bar.
pub(in crate::load_scenario) fn judge(
    breaches: &[Breach],
    storage: Option<&Storage>,
    held: &Held,
    (slow, synced_by): (Option<&Slow>, Option<&Slow>),
    own: &Histogram,
) -> (Vec<Rule>, Option<Excuse>) {
    let mut rules = decide(breaches, storage, held, slow, synced_by);
    let median = |breach: &Breach| (breach.budget, breach.quantile) == ("order_to_fill_us", "p50");
    let over = |breach: &Breach| own.count > 0 && !own.surely_within(0.5, breach.bar / 1e6);
    let mut broke = false;
    for (breach, rule) in breaches.iter().zip(&mut rules) {
        if median(breach) && over(breach) {
            (*rule, broke) = (Rule::Unexplained, true);
        }
    }
    let excused = storage.filter(|_| !broke).and_then(|storage| excuse(breaches, storage, held, slow, synced_by));
    (rules, excused)
}

/// What explains each of `breaches`: a stall the probe saw the storage make on its own, in `storage`, through which
/// the log's syncs, `held` (`syncs::LogSyncs::take`), held a command at least `STALLED` (`explained`); else, for the
/// order median and tails alone, the window's slow pace, `slow`, given only for a window whose pace is slow
/// (`Pace::slow`): the median by the log's median hold and the generator's lateness, or else by the node's own median,
/// or else by the median time outside the disk's stages, and a tail, in a window with such a stall, by the node's own
/// tail (`slowed`); else, for a tail in a window whose
/// node was quiet (`Pace::quiet`, given as `synced_by`, the window's `Slow`), the longest hold of any sync of the log
/// (`synced`); else nothing.
pub(in crate::load_scenario) fn decide(
    breaches: &[Breach],
    storage: Option<&Storage>,
    held: &Held,
    slow: Option<&Slow>,
    synced_by: Option<&Slow>,
) -> Vec<Rule> {
    let stall = storage.and_then(|storage| stalled(storage, held)).is_some();
    let rule = |breach: &Breach| {
        if stall && explained(breach, held) {
            Rule::Stall
        } else if synced_by.is_some_and(|slow| synced(breach, held, slow)) {
            Rule::Sync
        } else {
            slow.and_then(|slow| slowed(breach, slow, stall.then_some(held.longest))).unwrap_or(Rule::Unexplained)
        }
    };
    breaches.iter().map(rule).collect()
}

/// Why the runner's storage excuses a window with `breaches`, if it does: every breach is one it explains (`decide`).
pub(in crate::load_scenario) fn excuse(
    breaches: &[Breach],
    storage: &Storage,
    held: &Held,
    slow: Option<&Slow>,
    synced_by: Option<&Slow>,
) -> Option<Excuse> {
    let rules = decide(breaches, Some(storage), held, slow, synced_by);
    if breaches.is_empty() || rules.contains(&Rule::Unexplained) {
        return None;
    }
    let by = |rule: Rule| breaches.iter().zip(&rules).filter(move |(_, by)| **by == rule).map(|(breach, _)| breach);
    let mut reasons = Vec::new();
    if let Some(block) = stalled(storage, held).filter(|_| by(Rule::Stall).next().is_some()) {
        let waited = if by(Rule::Stall).any(|breach| breach.quantile == "p50") {
            format!(", {:.1} ms at the median over the window", held.median.as_secs_f64() * 1e3)
        } else {
            String::new()
        };
        let (during, window) = (block.host.disk_io?, storage.window.disk_io?);
        reasons.push(format!(
            "the probe's write blocked {:.0} ms, its disks completing {} I/Os and no flush meanwhile, against {} in \
             the window, and the log's syncs through the stalls it saw held a command up to {:.0} ms{waited}",
            block.blocked.as_secs_f64() * 1e3,
            during.ops,
            window.ops,
            held.longest.as_secs_f64() * 1e3
        ));
    }
    if by(Rule::Sync).next().is_some() {
        reasons.push(format!(
            "the node wrote no more for each command than in a passing run, and the log's longest sync held a command \
             {:.0} ms, and the order and frame tails stood within their bars and that hold",
            ms(held.longest_any)
        ));
    }
    if let Some(slow) =
        slow.filter(|_| rules.iter().any(|rule| matches!(rule, Rule::Lateness | Rule::Node | Rule::Stages)))
    {
        let mut within = Vec::new();
        // A window has one order median, so one of the three explains it.
        if by(Rule::Lateness).next().is_some() {
            within.push(format!(
                "the order median stood within its bar, the log's median hold of {:.1} ms and the generator's median \
                 lateness of {:.1} ms",
                ms(slow.hold),
                ms(slow.lateness)
            ));
        } else if by(Rule::Node).any(|breach| breach.quantile == "p50") {
            within.push(format!(
                "the node's own median for its market orders that filled stood within the bar and the log's median \
                 hold of {:.1} ms",
                ms(slow.hold)
            ));
        }
        if by(Rule::Stages).next().is_some() {
            within.push(format!(
                "the node's own median for its market orders that filled was not shown within the bar and the log's \
                 median hold of {:.1} ms, but its median time outside the log's sync and the wait for the log stood \
                 within the bar",
                ms(slow.hold)
            ));
        }
        if by(Rule::Node).any(|breach| breach.quantile != "p50") {
            within.push(format!(
                "the node's own tails for its market orders that filled stood within their bars and the log's longest \
                 hold of {:.0} ms through the storage's stalls",
                ms(held.longest)
            ));
        }
        reasons.push(format!(
            "the disks served each I/O slowly while the node wrote no more for each command than in a passing run, \
             and {}",
            within.join(", and ")
        ));
    }
    Some(Excuse { reason: reasons.join("; "), stalled: rules.contains(&Rule::Stall) })
}

/// Each of a window's breaches with the rule that explains it (`decide`), for its `LOAD` line.
pub(in crate::load_scenario) fn describe_decided(breaches: &[Breach], rules: &[Rule]) -> String {
    let each: Vec<String> = breaches
        .iter()
        .zip(rules)
        .map(|(breach, rule)| format!("{}:{}={}", breach.budget, breach.quantile, rule.name()))
        .collect();
    format!("[{}]", each.join(" "))
}

/// The probe's longest block in `storage` over which the storage stalled on its own, when the log's syncs through
/// the stalls it saw, `held`, held a command at least `STALLED`.
fn stalled(storage: &Storage, held: &Held) -> Option<Block> {
    storage
        .stalls
        .iter()
        .map(|stall| stall.block)
        .filter(|block| on_its_own(block, storage))
        .max_by_key(|block| block.blocked)
        .filter(|_| held.longest >= STALLED)
}

/// Whether the log's syncs through the probe's stalls over a window, `held`, explain `breach`: an
/// order-to-fill or stream-lag tail over its bar by no more than their longest hold, or an order-to-fill
/// median over its bar by no more than their median hold over the window, which is itself at least the bar.
fn explained(breach: &Breach, held: &Held) -> bool {
    // In the breach's unit: whole microseconds, or milliseconds.
    let unit = |hold: Duration| hold.as_micros() as f64 / if breach.budget.ends_with("_ms") { 1e3 } else { 1.0 };
    let tail = held_by_a_stall(breach) && breach.figure <= breach.bar + unit(held.longest);
    let median = (breach.budget, breach.quantile) == ("order_to_fill_us", "p50")
        && unit(held.median) >= breach.bar
        && breach.figure <= breach.bar + unit(held.median);
    tail || median
}

/// Whether the longest hold of any of the log's syncs over a window, `held`, explains `breach`: an order-to-fill or
/// stream-lag tail over its bar by no more than that hold, which must itself be at least `STALLED`, since a sync that
/// ran shorter is no stall of the storage's, and, for an order tail, whose node's own tail, from admission to reply,
/// stands within the bar and that hold too (`Slow::node_tail_within`), so the time is inside the node's timed path as
/// the hold is. It bounds what the log's syncs held a command whatever the probe saw, so it is given only where the
/// node wrote no more than a passing run (`Pace::quiet`), which a sync drawn out by the node's own writes would not
/// show; a median is never excused by it.
fn synced(breach: &Breach, held: &Held, slow: &Slow) -> bool {
    let longest = held.longest_any;
    let unit = longest.as_micros() as f64 / if breach.budget.ends_with("_ms") { 1e3 } else { 1.0 };
    let node = match (breach.budget, breach.quantile) {
        ("order_to_fill_us", "p99") => slow.node_tail_within(0.99, breach.bar, longest),
        ("order_to_fill_us", "p999") => slow.node_tail_within(0.999, breach.bar, longest),
        _ => true,
    };
    held_by_a_stall(breach) && longest >= STALLED && breach.figure <= breach.bar + unit && node
}

/// How a window's slow pace, `slow`, explains `breach`, if it does: an order-to-fill median within its bar, the log's
/// median hold and the generator's lateness (`Slow::bound_us`), or else whose node's own median stands within the bar
/// and the hold (`Slow::node_bound_us`), or else whose time outside the disk's stages stands within the bar
/// (`Slow::own_within`). When any stage was timed, the time outside the disk's stages must stand within the bar for
/// any of the three. In a window whose storage stalled on its own, with `stalled` the longest hold
/// of the log's syncs through those stalls, it also explains an order-to-fill tail whose node's own tail stands within
/// the bar and that hold (`Slow::node_tail_within`).
fn slowed(breach: &Breach, slow: &Slow, stalled: Option<Duration>) -> Option<Rule> {
    let share = match (breach.budget, breach.quantile) {
        ("order_to_fill_us", "p99") => 0.99,
        ("order_to_fill_us", "p999") => 0.999,
        ("order_to_fill_us", "p50") if breach.figure <= slow.bound_us(breach.bar) => return Some(Rule::Lateness),
        ("order_to_fill_us", "p50") if slow.node_within(breach.bar) => return Some(Rule::Node),
        ("order_to_fill_us", "p50") => return slow.own_within(breach.bar).then_some(Rule::Stages),
        _ => return None,
    };
    let longest = stalled?;
    slow.node_tail_within(share, breach.bar, longest).then_some(Rule::Node)
}

/// `duration` in milliseconds.
fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

/// Whether `breach` is a tail a stall of the storage can hold: an order-to-fill or stream-lag p99 or p999.
fn held_by_a_stall(breach: &Breach) -> bool {
    HELD_BY_THE_SYNC.contains(&breach.budget) && matches!(breach.quantile, "p99" | "p999")
}

/// Which of `windows` the storage covers: each excused one, and a neighbour of one its storage stalled over with
/// breaches, all of them tails a stall can hold. A neighbour with no breach measured something, one with a median or
/// busy-share breach is not a stall's, and a window that a slow pace alone excused covers no neighbour.
pub(in crate::load_scenario) fn covered(windows: &[Window]) -> Vec<bool> {
    let excused = |index: Option<usize>| {
        index.and_then(|index| windows.get(index)).and_then(|w| w.excused.as_ref()).is_some_and(|excuse| excuse.stalled)
    };
    let stalled = |window: &Window| !window.breaches.is_empty() && window.breaches.iter().all(held_by_a_stall);
    (0..windows.len())
        .map(|at| {
            let window = &windows[at];
            window.excused.is_some() || (stalled(window) && (excused(at.checked_sub(1)) || excused(Some(at + 1))))
        })
        .collect()
}
