//! `engine flow-report`: the fills a research piece's legs drew from a published log, written as a static
//! JSON file. For each leg (a market and a direction) it lists the fills from the piece's publication on, and
//! summarises the same leg's fills in the window before it as a baseline, each fill marked against the market's
//! index at 5 seconds, 1 hour and 1 day with the toxicity score's own markout (`index_markout_bps`).
//!
//! The report reads the log alone. It names no account, collects nothing about readers, and checks neither the
//! log's signatures nor its roots, which `engine replay` does.

mod collect;
mod report;

use std::fs;
use std::io::Write;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, bail, ensure};
use chrono::DateTime;
use clap::Args;
use engine_core::Engine;
use engine_core::toxicity::HORIZON_MS;
use engine_core::types::{MarketId, Millis, Side};

use crate::PublishedLog;
use crate::log::{self, LogEntry, SegmentedLog, Stop};
use collect::Collector;
pub use report::Report;

/// One hour in milliseconds.
const HOUR_MS: Millis = 3_600_000;

/// The horizons fills are marked at, as the report names them. The first is the toxicity score's own, which the
/// report states beside the log's parameters.
pub(crate) const HORIZONS: [(&str, Millis); 3] = [("5s", HORIZON_MS), ("1h", HOUR_MS), ("1d", 24 * HOUR_MS)];

/// `engine flow-report`'s arguments.
#[derive(Args)]
pub struct FlowReportArgs {
    /// The published log, as `engine replay --log` takes it: a log directory, a downloaded archive, a single log
    /// file, or a node's archive URL. A log's URL in an archive's bucket, which `engine replay` reads through a vault
    /// checkpoint, is not read here.
    #[arg(short, long)]
    log: PublishedLog,
    /// When the piece was published: an RFC 3339 time or Unix milliseconds.
    #[arg(long, value_parser = parse_published)]
    published: Millis,
    /// A leg the piece names, `MARKET:DIRECTION`: the market's symbol or id, and `buy` or `long`, `sell` or
    /// `short`, the side of the fills. A symbol names the market listed under it when the piece was published,
    /// whatever it was called before or is called after. Repeat for each leg.
    #[arg(long = "leg", required = true)]
    legs: Vec<Leg>,
    /// How long before and after publication the baseline and the report's fills run, in hours.
    #[arg(long, default_value_t = NonZeroU32::new(168).expect("nonzero"))]
    window_hours: NonZeroU32,
    /// Where to write the report, which must not exist yet; standard output when absent.
    #[arg(short, long)]
    out: Option<PathBuf>,
    /// A node config whose `[archive]` names the log's bucket: the segments a `--log` directory lacks, as a node's
    /// local window removes them, are put back into it first.
    #[arg(long)]
    archive_config: Option<PathBuf>,
}

/// A market and the side of the fills a piece names it for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Leg {
    pub market: MarketRef,
    pub side: Side,
}

/// A market as the command line names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MarketRef {
    Id(MarketId),
    Symbol(String),
}

impl std::fmt::Display for MarketRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Id(id) => write!(f, "{id}"),
            Self::Symbol(symbol) => f.write_str(symbol),
        }
    }
}

impl std::fmt::Display for Leg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.market, if self.side == Side::Buy { "buy" } else { "sell" })
    }
}

impl FromStr for Leg {
    type Err = anyhow::Error;

    /// Error cases:
    /// - no `:`, an empty market, or a direction other than `buy`, `long`, `sell` or `short`
    fn from_str(arg: &str) -> anyhow::Result<Self> {
        let (market, direction) = arg.rsplit_once(':').with_context(|| format!("{arg} is not MARKET:DIRECTION"))?;
        ensure!(!market.is_empty(), "{arg} names no market");
        let side = match direction {
            "buy" | "long" => Side::Buy,
            "sell" | "short" => Side::Sell,
            other => bail!("{other} is not a direction: buy, long, sell or short"),
        };
        let market = market.parse().map_or_else(|_| MarketRef::Symbol(market.to_owned()), MarketRef::Id);
        Ok(Self { market, side })
    }
}

/// An RFC 3339 time or Unix milliseconds, as milliseconds.
fn parse_published(arg: &str) -> anyhow::Result<Millis> {
    match arg.parse::<Millis>() {
        Ok(ms) => Ok(ms),
        Err(_) => Ok(DateTime::parse_from_rfc3339(arg)
            .with_context(|| format!("{arg} is neither Unix milliseconds nor an RFC 3339 time"))?
            .timestamp_millis()),
    }
}

/// The spans the report reads: the baseline `[from, published)` and the fills `[published, until)`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Window {
    pub from: Millis,
    pub published: Millis,
    pub until: Millis,
}

impl Window {
    fn new(published: Millis, hours: NonZeroU32) -> anyhow::Result<Self> {
        let span = Millis::from(hours.get()) * HOUR_MS;
        let (from, until) = (published.checked_sub(span), published.checked_add(span));
        let (Some(from), Some(until)) = (from, until) else { bail!("the window runs past the times a log holds") };
        Ok(Self { from, published, until })
    }
}

/// Runs `engine flow-report`: reads the log and writes the report to `--out` or standard output.
/// Error cases:
/// - the log cannot be read or downloaded, or a directory's segments put back (`PublishedLog::local_filled`)
/// - see `build`, or `--out` exists or cannot be written
pub fn run(args: FlowReportArgs) -> anyhow::Result<()> {
    let window = Window::new(args.published, args.window_hours)?;
    // The output is claimed first, so a path that exists costs no download or replay.
    let mut out = args.out.as_deref().map(create_new).transpose()?;
    let report = args
        .log
        .local_filled(None, args.archive_config.as_deref())
        .and_then(|local| build(local.path(), &args.legs, window));
    let written = report.and_then(|report| {
        let mut bytes = serde_json::to_vec_pretty(&report).context("encoding the report")?;
        bytes.push(b'\n');
        match &mut out {
            Some(file) => file.write_all(&bytes).and_then(|()| file.sync_all()).context("writing the report"),
            None => std::io::stdout().write_all(&bytes).context("writing the report"),
        }
    });
    if let (Err(_), Some(path)) = (&written, &args.out) {
        let _ = fs::remove_file(path);
    }
    written
}

/// The report of the log at `path` for `legs` around `window`: every command applied, as a replay applies it, and
/// each fill in a leg's market and direction collected as it is booked and marked as the engine marks it. A leg
/// named by symbol is the market listed under that symbol when the piece was published (`named_by_id`), and the
/// whole window is read by that market's id.
/// Error cases:
/// - the log cannot be read, or a command does not apply
/// - a leg names a market the log never lists, or a symbol nothing was listed under when the piece was published,
///   or two legs name the same market and direction
pub(crate) fn build(path: &Path, legs: &[Leg], window: Window) -> anyhow::Result<Report> {
    let dir = fs::metadata(path).with_context(|| format!("no readable log at {}", path.display()))?.is_dir();
    let legs = named_by_id(path, dir, legs, window.published)?;
    let mut engine = Engine::new();
    let mut collector = Collector::new(&legs, window)?;
    read_log(path, dir, |entry| {
        if let LogEntry::Command(command) = entry {
            let at = command.sequenced.seq;
            let events =
                engine.apply(&command.sequenced).with_context(|| format!("command at seq {at} does not apply"))?;
            collector.observe(&engine, &command.sequenced, &events)?;
            // No root is computed, so the record of what changed would otherwise grow with every command.
            engine.discard_changed_keys();
        }
        Ok(())
    })?;
    collector.finish(&engine)
}

/// `legs` with each symbol replaced by the id of the market listed under it when the piece was published: after the
/// last command stamped before `published`, which a first pass over the log applies and stops at. A market renamed
/// since, or before, is found by the symbol the piece used, and its fills before the rename are the leg's too.
/// A report with a symbol leg applies the commands before publication twice.
/// Error cases:
/// - the log cannot be read, or a command does not apply
/// - the log's commands, or those before the publication, do not hold the publication time
/// - nothing was listed under a leg's symbol then
fn named_by_id(path: &Path, dir: bool, legs: &[Leg], published: Millis) -> anyhow::Result<Vec<Leg>> {
    if legs.iter().all(|leg| matches!(leg.market, MarketRef::Id(_))) {
        return Ok(legs.to_vec());
    }
    let mut engine = Engine::new();
    let mut span: Option<(Millis, Millis)> = None;
    let read = read_log(path, dir, |entry| {
        if let LogEntry::Command(command) = entry {
            let ts = command.sequenced.ts;
            span = Some((span.map_or(ts, |(first, _)| first), ts));
            if ts >= published {
                return Err(Stop.into());
            }
            let at = command.sequenced.seq;
            engine.apply(&command.sequenced).with_context(|| format!("command at seq {at} does not apply"))?;
            engine.discard_changed_keys();
        }
        Ok(())
    });
    if let Err(error) = read
        && !error.is::<Stop>()
    {
        return Err(error);
    }
    let (first_ts, last_ts) = span.context("the log holds no command")?;
    ensure_holds(first_ts, last_ts, published)?;
    legs.iter()
        .map(|leg| match &leg.market {
            MarketRef::Id(_) => Ok(leg.clone()),
            MarketRef::Symbol(symbol) => {
                let listed = engine.markets().values().find(|m| &m.spec.symbol == symbol);
                let id = listed.map(|m| m.spec.id);
                let id =
                    id.with_context(|| format!("the log lists no market {symbol} when the piece was published"))?;
                Ok(Leg { market: MarketRef::Id(id), side: leg.side })
            }
        })
        .collect()
}

/// Checks that commands from `first_ts` to `last_ts` hold the publication.
/// Error cases:
/// - `published` is before `first_ts` or after `last_ts`
pub(super) fn ensure_holds(first_ts: Millis, last_ts: Millis, published: Millis) -> anyhow::Result<()> {
    ensure!(
        (first_ts..=last_ts).contains(&published),
        "the log's commands run from {first_ts} to {last_ts} ms, which does not hold the publication time {published}"
    );
    Ok(())
}

/// Reads the log at `path`, a directory of segments or a single file, entry by entry.
/// Error cases:
/// - the log cannot be read, or `visit` fails
fn read_log(path: &Path, dir: bool, mut visit: impl FnMut(LogEntry) -> anyhow::Result<()>) -> anyhow::Result<()> {
    if dir { SegmentedLog::open_while_writing(path, &mut visit).map(drop) } else { log::read_file(path, &mut visit) }
}

/// Creates `out`, which must not exist yet.
/// Error cases:
/// - `out` exists or cannot be created
fn create_new(out: &Path) -> anyhow::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(out)
        .with_context(|| format!("creating {}, which must not exist yet", out.display()))
}

#[cfg(test)]
mod catch_up_tests;
#[cfg(test)]
mod support;
#[cfg(test)]
mod tests;
