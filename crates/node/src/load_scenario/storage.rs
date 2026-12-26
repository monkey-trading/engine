//! The runner's storage, timed apart from the node, and the windows a stall of it excuses. The load
//! generator, a process of its own, runs a thread that writes a page over the start of a file it keeps
//! on the node's filesystem every `PERIOD`, directly and synchronously (`O_DIRECT | O_DSYNC`), so no page
//! cache, journal or other file's lock lies in its path, and keeps each write's block: its time less what
//! the thread spent on a CPU or waiting for one, as the kernel's scheduler counts it
//! (`/proc/thread-self/schedstat`), which leaves the device's own latency, with what the disks under
//! that filesystem did over the same write (`host::backing_disks`). On a healthy runner a write holds
//! the thread a few milliseconds; when the storage itself stalls, it holds it too.
//!
//! The generator reads the probe as it closes each window, a block counting in the window it ended in:
//! one that ended `MARGIN` or more before the generator began taking the window's samples counts in it,
//! one that ended after it had taken them counts in the next, and one that ended in between counts in
//! neither, since the orders and frames it held may land on either side.
//!
//! A window is excused only by holds of the log that ran through stalls the probe saw, or for its order median
//! by a slow pace (below), never by the node's figures alone. A stall is a block of at least `STALLED` over
//! which the disks under the probe's file completed no flush, which may destage writes the node made earlier,
//! and less than half the I/O and bytes a second they completed over the window, reads and discards included,
//! so they stalled rather than worked through a load, the node's included. The log's own syncs, timed on its
//! sync thread (`syncs`), give how long such a stall held the window's orders and frames: one write of the probe is
//! one I/O, while a sync of the log waits on several and a command can wait on two syncs, so the probe's
//! block understates the hold. Only a hold whose syncs ran through a stall counts, so a sync the node's
//! own work drew out, away from the stalls, bounds nothing. Those holds must reach `STALLED`, and every
//! breach of the window must be one they explain: an order-to-fill or stream-lag tail over its bar by no
//! more than their longest, or an order-to-fill median over its bar by no more than their median over the
//! window's time, which must itself be at least the bar, so that holds through the storage's stalls kept
//! over half the window's orders past it. An order path slower throughout by more than its bar's slack
//! stands past either bound however the storage stalled, and a stall in the node's own code, or cores it
//! keeps busy, leaves the probe unblocked; a few orders slowed by no more than the longest hold, in a
//! window the storage stalled, are not told from the stall, and its neighbours may be covered with it
//! (`covered`). A price's stamp, which does not wait on the sync, and the busy share are never excused.
//!
//! The probe also reports, for each window, the median of its blocks and how many were `STALLED` or
//! longer, which excuse nothing. The window's pace (`Pace`) is how long the host waited on storage for each I/O the
//! disks under the probe's file completed, and how many bytes the node wrote for each command it sequenced. A disk can
//! serve every I/O slowly for a whole window without the probe's write blocking, since each sync of the log goes
//! through the filesystem's journal and the probe's direct write does not, and a host waiting on such a disk holds the
//! generator's orders too. A pace is slow when the disks waited `SLOW_IO` or more for each I/O while the node wrote no
//! more for each command than in a passing run, `NODE_BYTES_PER_COMMAND`: the storage set the pace, not the node. A
//! slow pace excuses the order median alone, and only as far as the median hold of every sync of the log over the
//! window and the generator's median lateness in handing out the orders reach past its bar (`Slow`): time the
//! storage and the generator's host spent that the node's order path did not. It excuses no tail and covers no
//! neighbour.
//!
//! A stall that straddles a window's edge holds orders in the next window too, which the probe's block
//! and the log's hold counted in it may not reach, so a window beside an excused one whose every breach
//! is a tail a stall can hold is covered with it (`covered`). A leg with fewer than `MIN_JUDGED` of its
//! windows left to judge measured too little to say either way: it is inconclusive and runs again on the
//! same node (`rerun`), as does one in which a median broke in a window left to judge, which breaks the bar
//! however few windows are left. A host
//! whose scheduler counts no thread's time, that names no disk under the probe's file or whose filesystem takes no direct writes runs no
//! probe, since it could excuse nothing.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::ErrorKind;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::load_scenario::Window;
use crate::load_scenario::host::{Waited, Waits, backing_disks};
use crate::load_scenario::report::{Breach, Delta};
use crate::load_scenario::syncs::Held;

/// How often the probe writes.
const PERIOD: Duration = Duration::from_millis(50);
/// What each write writes: one page, at the alignment a direct write needs.
const PAGE: usize = 4096;
/// The shortest block, or hold of the log's syncs, that shows the storage stalled: twice the
/// order-to-fill p99 bar, and some twice the longest a healthy Azure runner held a probe that appended and
/// synced a page over 1,536 seconds, 29 ms.
const STALLED: Duration = Duration::from_millis(50);
/// How long before the generator begins taking a window's samples a block must have ended to count in
/// it: the orders and frames a stall held leave once it ends, and reach the generator within a few
/// milliseconds.
pub(super) const MARGIN: Duration = Duration::from_millis(100);
/// The fewest windows a leg must have left to judge, once the storage's are excused, for a tail over its
/// bar to fail it: three of five, a majority and the least for which a tail is allowed a miss
/// (`judged * MISSES / WINDOWS` is 0 below it, so one window would decide the leg).
pub(super) const MIN_JUDGED: usize = 3;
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

/// The probe's thread, which stops when this is dropped.
pub(super) struct Probe {
    shared: Arc<Shared>,
}

struct Shared {
    /// The disks under the probe's file.
    disks: BTreeSet<String>,
    blocks: Mutex<Blocks>,
    stop: AtomicBool,
}

/// The blocks of the writes that ended since the last cut, at `since`, with when each ended, and the
/// disks' totals at the cut.
struct Blocks {
    since: Instant,
    host: Waits,
    ended: Vec<(Instant, Block)>,
}

/// One write of the probe: how long it held the thread blocked, and what the disks under the probe's
/// file did over it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Block {
    pub blocked: Duration,
    pub host: Waited,
}

/// What the probe saw over a window: its longest block, the median of its blocks and how many were
/// `STALLED` or longer (both over the blocks the longest is taken from, reported only), each of those
/// `STALLED` or longer with when its write ended, what the disks under its file did over the window, and
/// the window's length in seconds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Storage {
    pub block: Block,
    pub median: Duration,
    pub slow: usize,
    pub stalls: Vec<Stall>,
    pub window: Waited,
    pub secs: f64,
}

/// What a window shows of the storage's pace: the host's storage wait for each I/O the disks under the probe's file
/// completed, and the bytes the node wrote for each command it sequenced; each None where nothing was counted to take
/// it from.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Pace {
    pub io_wait_per_io: Option<Duration>,
    pub bytes_per_command: Option<f64>,
}

/// What a window's slow pace (`Pace::slow`) may excuse of its order median: the median hold of every sync of the log
/// over the window's time, and the median time the generator handed its orders out late, which the runner's storage and
/// host spent and the node's order path did not.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Slow {
    pub hold: Duration,
    pub lateness: Duration,
}

/// Why the runner's storage excuses a window, and whether a stall it made on its own explains any of its breaches,
/// so the stall, straddling the window's edge, may hold its neighbours' tails too (`covered`).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Excuse {
    pub reason: String,
    pub stalled: bool,
}

/// A block of the probe of `STALLED` or longer, and how many microseconds before the window's cut its
/// write ended, so the node's side places it on its own clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Stall {
    pub block: Block,
    pub ended_us_before_cut: u64,
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

impl Probe {
    /// Starts writing a page over the start of `dir/storage-probe` every `PERIOD`, or None on a host
    /// whose scheduler counts no thread's time, that names no disk under the file or whose filesystem
    /// takes no direct writes.
    /// Error cases:
    /// - the file cannot be created or first written but for want of direct writes, or the thread
    ///   cannot start
    pub(super) fn start(dir: &Path) -> std::io::Result<Option<Self>> {
        let path = dir.join("storage-probe");
        // A page at the alignment a direct write needs, the heap block staying put as the buffer moves,
        // and of bytes no layer below could take for a hole.
        let mut buffer = vec![0xa5u8; 2 * PAGE];
        let at = buffer.as_ptr().align_offset(PAGE);
        // The first write gives the page its place on the disk, so each later one only overwrites it.
        let file = match open_direct(&path).and_then(|file| file.write_all_at(&buffer[at..at + PAGE], 0).map(|()| file))
        {
            Ok(file) => file,
            Err(error) if matches!(error.kind(), ErrorKind::InvalidInput | ErrorKind::Unsupported) => return Ok(None),
            Err(error) => return Err(error),
        };
        let Some(disks) = backing_disks(&path).filter(|_| scheduled_ns().is_some()) else { return Ok(None) };
        let shared = Arc::new(Shared::new(disks, Instant::now()));
        let probe = shared.clone();
        std::thread::Builder::new().name("storage-probe".into()).spawn(move || {
            let page = &mut buffer[at..at + PAGE];
            while !probe.stop.load(Ordering::Relaxed) {
                // The scheduler's counts enclose the write's time, and the disks' readings enclose both.
                let host = Waits::now_on(&probe.disks);
                let scheduled = scheduled_ns();
                let began = Instant::now();
                let written = file.write_all_at(page, 0);
                let (took, ended) = (began.elapsed(), Instant::now());
                let scheduled = scheduled.zip(scheduled_ns()).map(|(before, after)| after.saturating_sub(before));
                let host = Waits::now_on(&probe.disks).since(&host);
                if let Err(error) = written {
                    // A probe that cannot write shows no stall, so it excuses nothing.
                    eprintln!("LOAD storage probe stopped: {error}");
                    return;
                }
                probe.record(Block { blocked: blocked(took, scheduled), host }, ended);
                // Each write carries bytes the last did not, so no layer below can pass it by.
                page[0] = page[0].wrapping_add(1);
                std::thread::sleep(PERIOD);
            }
        })?;
        Ok(Some(Probe { shared }))
    }

    /// What the probe saw over the window whose samples the generator began taking at `begun` and had
    /// taken by `cut`.
    pub(super) fn take(&self, begun: Instant, cut: Instant) -> Storage {
        self.shared.take(begun, cut, Waits::now_on(&self.shared.disks))
    }
}

impl Pace {
    /// The pace of a window the probe read as `storage`, if it ran, over which the node did `node`: no wait for a
    /// window whose disks completed no I/O, and no bytes for one whose node sequenced no command.
    pub(super) fn of(storage: Option<&Storage>, node: &Delta) -> Self {
        let window = storage.map(|storage| storage.window).unwrap_or_default();
        let ops = window.disk_io.map(|io| io.ops).filter(|ops| *ops > 0);
        let io_wait_per_io = window.io_ms.zip(ops).map(|(ms, ops)| Duration::from_secs_f64(ms / 1e3 / ops as f64));
        let bytes_per_command =
            node.written_bytes.filter(|_| node.commands >= 1.0).map(|written| written as f64 / node.commands);
        Pace { io_wait_per_io, bytes_per_command }
    }

    /// Whether the window's disks served each I/O slowly, `SLOW_IO` or more, while the node wrote no more for each
    /// command than in a passing run, `NODE_BYTES_PER_COMMAND`: the storage, not the node, set the window's pace.
    pub(super) fn slow(&self) -> bool {
        self.io_wait_per_io.is_some_and(|wait| wait >= SLOW_IO)
            && self.bytes_per_command.is_some_and(|bytes| bytes <= NODE_BYTES_PER_COMMAND)
    }
}

impl Slow {
    /// The most an order median of `bar` microseconds may stand at to be excused: the bar, the log's median hold and
    /// the generator's median lateness.
    pub(super) fn bound_us(&self, bar: f64) -> f64 {
        bar + (self.hold + self.lateness).as_micros() as f64
    }
}

impl Shared {
    /// The probe's state from `since`, its first window's start.
    fn new(disks: BTreeSet<String>, since: Instant) -> Self {
        let blocks = Blocks { since, host: Waits::now_on(&disks), ended: Vec::new() };
        Shared { disks, blocks: Mutex::new(blocks), stop: AtomicBool::new(false) }
    }

    /// Keeps `block`, of a write that `ended`, unless it ended before the last cut, whose window is read.
    fn record(&self, block: Block, ended: Instant) {
        let mut blocks = self.blocks.lock().expect("the probe's blocks");
        if ended >= blocks.since {
            blocks.ended.push((ended, block));
        }
    }

    /// The window whose samples were begun at `begun` and taken by `cut`, the disks' totals then being
    /// `host`: its longest block of those that ended `MARGIN` or more before `begun`, with the median and
    /// the count of `STALLED` or longer of the same blocks, those blocks with when they ended, and what the
    /// disks did since the last cut. A block that ended after the cut is kept for the next window, and one
    /// that ended between counts in neither.
    fn take(&self, begun: Instant, cut: Instant, host: Waits) -> Storage {
        let mut blocks = self.blocks.lock().expect("the probe's blocks");
        let (window, secs) = (host.since(&blocks.host), cut.saturating_duration_since(blocks.since).as_secs_f64());
        let in_time = |ended: &Instant| ended.checked_add(MARGIN).is_some_and(|counted| counted <= begun);
        let counted: Vec<(Instant, Block)> = blocks.ended.iter().filter(|(ended, _)| in_time(ended)).copied().collect();
        let block = counted.iter().map(|(_, block)| *block).max_by_key(|block| block.blocked).unwrap_or_default();
        let mut sorted: Vec<Duration> = counted.iter().map(|(_, block)| block.blocked).collect();
        sorted.sort_unstable();
        // The upper median of an even count.
        let median = sorted.get(sorted.len() / 2).copied().unwrap_or_default();
        let slow = sorted.iter().filter(|blocked| **blocked >= STALLED).count();
        let before_cut =
            |ended: Instant| u64::try_from(cut.saturating_duration_since(ended).as_micros()).unwrap_or(u64::MAX);
        let stalls = counted
            .iter()
            .filter(|(_, block)| block.blocked >= STALLED)
            .map(|(ended, block)| Stall { block: *block, ended_us_before_cut: before_cut(*ended) })
            .collect();
        blocks.ended.retain(|(ended, _)| *ended > cut);
        (blocks.since, blocks.host) = (cut, host);
        Storage { block, median, slow, stalls, window, secs }
    }
}

/// `path` opened for direct, synchronous writes, each done once the device has it; refused as invalid
/// where the filesystem takes none.
#[cfg(target_os = "linux")]
fn open_direct(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .custom_flags(nix::libc::O_DIRECT | nix::libc::O_DSYNC)
        .open(path)
}

/// Direct writes are Linux's.
#[cfg(not(target_os = "linux"))]
fn open_direct(_path: &Path) -> std::io::Result<File> {
    Err(std::io::Error::new(ErrorKind::Unsupported, "direct writes are Linux's"))
}

#[cfg(test)]
impl Probe {
    /// A probe with no thread whose first window starts at `since`, and whose blocks a test records.
    pub(super) fn idle(since: Instant) -> Self {
        Probe { shared: Arc::new(Shared::new(BTreeSet::new(), since)) }
    }

    /// Records `block`, of a write that `ended`, as the probe's thread does.
    pub(super) fn record(&self, block: Block, ended: Instant) {
        self.shared.record(block, ended);
    }
}

/// How long a write of `took` held the thread blocked: less its `scheduled` nanoseconds on a CPU or
/// waiting for one, a request its plug held while it waited for a CPU included, and nothing where the
/// scheduler does not count them, since then a wait for a CPU cannot be told from a block.
fn blocked(took: Duration, scheduled: Option<u64>) -> Duration {
    scheduled.map_or(Duration::ZERO, |scheduled| took.saturating_sub(Duration::from_nanos(scheduled)))
}

/// The calling thread's time on a CPU and waiting for one, in nanoseconds; None where the host does
/// not report it.
fn scheduled_ns() -> Option<u64> {
    std::fs::read_to_string("/proc/thread-self/schedstat").ok().as_deref().and_then(on_cpu_and_queued_ns)
}

/// The sum of a `schedstat`'s first two fields: the time on a CPU and the time waiting for one.
fn on_cpu_and_queued_ns(schedstat: &str) -> Option<u64> {
    let mut fields = schedstat.split_whitespace().map(str::parse::<u64>);
    Some(fields.next()?.ok()? + fields.next()?.ok()?)
}

/// The probe's part of a window's `LOAD` line: its longest block with what the disks did over it, the
/// median block and the count of blocks of `STALLED` or more, then what the disks did over the window;
/// `n/a` where no probe ran.
pub(super) fn describe(reading: Option<&Storage>) -> String {
    reading.map_or_else(
        || "n/a".to_owned(),
        |reading| {
            let Storage { block, median, slow, window, .. } = reading;
            format!(
                "[blocked_ms={} median_ms={:.1} slow_blocks={slow} {}] window=[{window}]",
                block.blocked.as_millis(),
                median.as_secs_f64() * 1e3,
                block.host
            )
        },
    )
}

/// The pace's part of a window's `LOAD` line: the storage wait for each I/O and the node's bytes for each command.
pub(super) fn describe_pace(pace: &Pace) -> String {
    let wait = pace.io_wait_per_io.map_or_else(|| "n/a".to_owned(), |wait| format!("{:.3}", wait.as_secs_f64() * 1e3));
    let bytes = pace.bytes_per_command.map_or_else(|| "n/a".to_owned(), |bytes| format!("{bytes:.0}"));
    format!("[io_wait_per_io_ms={wait} node_bytes_per_command={bytes}]")
}

/// When each of `storage`'s stalls held the storage on its own, on the clock of a window cut at `cut`:
/// each block of at least `STALLED` over which the disks under the probe's file completed no flush, which
/// may destage writes the node made earlier, and less than half the I/O and bytes a second they completed
/// over the window, reads and discards included, so they stalled rather than worked through a load, the
/// node's included.
pub(super) fn stalled_at(storage: &Storage, cut: Instant) -> Vec<(Instant, Instant)> {
    let at = |stall: &Stall| {
        let ended = cut.checked_sub(Duration::from_micros(stall.ended_us_before_cut)).unwrap_or(cut);
        (ended.checked_sub(stall.block.blocked).unwrap_or(ended), ended)
    };
    storage.stalls.iter().filter(|stall| on_its_own(&stall.block, storage)).map(at).collect()
}

/// Whether the disks under the probe's file stalled on their own over `block`, of a window `storage` read:
/// it lasted at least `STALLED`, with no flush and under half the window's I/O and bytes a second.
fn on_its_own(block: &Block, storage: &Storage) -> bool {
    let (Some(during), Some(window)) = (block.host.disk_io, storage.window.disk_io) else { return false };
    // Under half the window's rate: `during / blocked < over_window / window / 2`, in whole microseconds.
    let (blocked_us, window_us) = (block.blocked.as_micros(), (storage.secs * 1e6) as u128);
    let slower =
        |during: u64, over_window: u64| u128::from(during) * window_us * 2 < u128::from(over_window) * blocked_us;
    block.blocked >= STALLED
        && during.flushes == 0
        && slower(during.ops, window.ops)
        && slower(during.bytes, window.bytes)
}

/// Why the runner's storage excuses a window with `breaches`, if it does: every breach is one it explains, by the
/// stalls the probe saw the storage make on its own, in `storage`, through which the log's syncs, `held`
/// (`syncs::LogSyncs::take`), held a command at least `STALLED` (`explained`), or, for the order median alone, by the
/// window's slow pace, `slow`, given only for a window whose pace is slow (`Pace::slow`), as far as it bounds
/// (`Slow::bound_us`).
pub(super) fn excuse(breaches: &[Breach], storage: &Storage, held: &Held, slow: Option<Slow>) -> Option<Excuse> {
    let block = storage
        .stalls
        .iter()
        .map(|stall| stall.block)
        .filter(|block| on_its_own(block, storage))
        .max_by_key(|block| block.blocked)
        .filter(|_| held.longest >= STALLED);
    let by_stall = |breach: &Breach| block.is_some() && explained(breach, held);
    let by_pace = |breach: &Breach| slow.is_some_and(|slow| slowed(breach, &slow));
    if breaches.is_empty() || !breaches.iter().all(|breach| by_stall(breach) || by_pace(breach)) {
        return None;
    }
    let mut reasons = Vec::new();
    if let Some(block) = block.filter(|_| breaches.iter().any(by_stall)) {
        let waited = if breaches.iter().any(|breach| breach.quantile == "p50" && by_stall(breach)) {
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
    if let Some(slow) = slow.filter(|_| !breaches.iter().all(by_stall)) {
        reasons.push(format!(
            "the disks served each I/O slowly while the node wrote no more for each command than in a passing run, \
             and the order median stands within its bar, the log's median hold of {:.1} ms and the generator's \
             median lateness of {:.1} ms",
            slow.hold.as_secs_f64() * 1e3,
            slow.lateness.as_secs_f64() * 1e3
        ));
    }
    let stalled = block.is_some() && breaches.iter().any(by_stall);
    Some(Excuse { reason: reasons.join("; "), stalled })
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

/// Whether a window's slow pace, `slow`, explains `breach`: an order-to-fill median at most its bound
/// (`Slow::bound_us`).
fn slowed(breach: &Breach, slow: &Slow) -> bool {
    (breach.budget, breach.quantile) == ("order_to_fill_us", "p50") && breach.figure <= slow.bound_us(breach.bar)
}

/// Whether `breach` is a tail a stall of the storage can hold: an order-to-fill or stream-lag p99 or p999.
fn held_by_a_stall(breach: &Breach) -> bool {
    HELD_BY_THE_SYNC.contains(&breach.budget) && matches!(breach.quantile, "p99" | "p999")
}

/// Which of `windows` the storage covers: each excused one, and a neighbour of one its storage stalled over with
/// breaches, all of them tails a stall can hold. A neighbour with no breach measured something, one with a median or
/// busy-share breach is not a stall's, and a slow pace holds no tail.
pub(super) fn covered(windows: &[Window]) -> Vec<bool> {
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

#[cfg(test)]
mod tests;
