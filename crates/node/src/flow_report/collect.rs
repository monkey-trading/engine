//! The pass over the log: each command applied, the fills of the report's legs collected as they are booked and
//! each marked at its horizons as the toxicity score marks a fill, against the index the engine holds at the first
//! command stamped at or after the horizon.
//!
//! A horizon settles only at a command that reached its markout pass, which `Engine::markouts_processed` reports. A
//! command that returns before that pass, such as an activation or a deferred catch-up, settles nothing. The markout
//! reads the index that `Engine::markout_index` gives at the command where the horizon settles.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use anyhow::{Context, bail, ensure};
use engine_core::command::Sequenced;
use engine_core::event::{Event, Fill};
use engine_core::fixed::Rounding;
use engine_core::toxicity::HORIZON_MS;
use engine_core::types::{MarketId, Millis};
use engine_core::{Engine, Fixed, index_markout_bps};

use super::report::{self, Markout, Report};
use super::{HORIZONS, Leg, MarketRef, Window, ensure_holds};

/// A fill of one of the report's legs.
pub(super) struct Observed {
    /// When the engine booked it, which a catch-up over a boundary puts before the command's stamp.
    pub ts: Millis,
    pub leg: usize,
    pub qty: Fixed,
    pub price: Fixed,
    /// The index the fill was priced from.
    pub index: Fixed,
    /// Whether the fill grew the account's position, as against closing some of it.
    pub increases: bool,
    /// What its markouts are measured from: its index, in the market's units as of now, which a split rescales.
    base: Fixed,
    /// Each horizon's markout once it is settled.
    pub markouts: [Option<Markout>; HORIZONS.len()],
    /// The time of the command each horizon settled at, which is when the index it was marked against was taken.
    pub settled: [Option<Millis>; HORIZONS.len()],
}

/// The log's extent.
#[derive(Clone, Copy)]
pub(super) struct Extent {
    pub first_seq: u64,
    pub last_seq: u64,
    pub first_ts: Millis,
    pub last_ts: Millis,
}

pub(super) struct Collector<'a> {
    legs: &'a [Leg],
    pub(super) window: Window,
    /// The market each leg names, by id.
    markets: Vec<MarketId>,
    /// Each leg's market's symbol when the piece was published, or its first once listed if that is later.
    labels: Vec<Option<String>>,
    pub(super) fills: Vec<Observed>,
    /// The close-outs of each leg's market and direction in the window, whose fills the report leaves out: the
    /// engine forced them, and no reader's trade is among them. The leg and the time.
    pub(super) close_outs: Vec<(usize, Millis)>,
    /// The horizons not yet settled, by the time each is due, as the engine queues its markouts: the fill's number
    /// and the horizon's.
    due: BinaryHeap<Reverse<(Millis, usize, usize)>>,
    pub(super) extent: Option<Extent>,
}

impl<'a> Collector<'a> {
    /// Error cases:
    /// - a leg names its market by symbol, which the caller resolves to an id first (`named_by_id`)
    /// - two legs name the same market and direction
    pub(super) fn new(legs: &'a [Leg], window: Window) -> anyhow::Result<Self> {
        for (at, leg) in legs.iter().enumerate() {
            ensure!(!legs[..at].contains(leg), "{leg} is named twice");
        }
        let markets = legs
            .iter()
            .map(|leg| match &leg.market {
                MarketRef::Id(id) => Ok(*id),
                MarketRef::Symbol(_) => bail!("{leg} names its market by symbol, not by id"),
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(Self {
            legs,
            window,
            markets,
            labels: vec![None; legs.len()],
            fills: Vec::new(),
            close_outs: Vec::new(),
            due: BinaryHeap::new(),
            extent: None,
        })
    }

    /// Takes one applied command: its splits' rescaling of the bases still waiting, its fills in the legs and then the
    /// horizons now due.
    /// Error cases:
    /// - the engine timed other fills than the command logged
    /// - a split leaves a fill's base zero or past what a `Fixed` holds
    pub(super) fn observe(&mut self, engine: &Engine, command: &Sequenced, events: &[Event]) -> anyhow::Result<()> {
        let extent = self.extent.get_or_insert(Extent {
            first_seq: command.seq,
            last_seq: command.seq,
            first_ts: command.ts,
            last_ts: command.ts,
        });
        (extent.last_seq, extent.last_ts) = (command.seq, command.ts);
        self.label(engine, command.ts);
        // The engine times each fill at its booking, which a catch-up over a boundary puts before the command's stamp.
        let times = engine.fill_times();
        let logged = events.iter().filter(|event| matches!(event, Event::Fill(_))).count();
        ensure!(
            times.len() == logged,
            "the engine timed {} fills at seq {} and logged {logged}",
            times.len(),
            command.seq
        );
        let mut booked = times.iter().copied();
        // In the events' order, so a fill is rescaled by the splits after it and not by those before it.
        for event in events {
            match event {
                Event::CorporateSplit { market, new_units, old_units, .. } => self
                    .rescale(*market, *old_units, *new_units)
                    .with_context(|| format!("the split at seq {} leaves a fill's base unusable", command.seq))?,
                Event::Fill(fill) => self.book(fill, booked.next().expect("counted above")),
                _ => {}
            }
        }
        if engine.markouts_processed() {
            self.settle(engine, command.ts);
        }
        Ok(())
    }

    /// Takes a fill booked at `ts` in the window, if it is one of a leg's, and queues its horizons from `ts`, as the
    /// engine queues its markout.
    fn book(&mut self, fill: &Fill, ts: Millis) {
        if ts < self.window.from || ts >= self.window.until {
            return;
        }
        let Some(leg) =
            (0..self.legs.len()).find(|&leg| self.markets[leg] == fill.market && self.legs[leg].side == fill.side)
        else {
            return;
        };
        if fill.liquidation {
            self.close_outs.push((leg, ts));
            return;
        }
        // As the engine reads it: any quantity that opens exposure, a reversal's included, grows the position.
        let before = fill.position - fill.qty.mul_int(fill.side.sign());
        let increases = before.is_zero() || before.signum() == fill.side.sign() || fill.qty > before.abs();
        let at = self.fills.len();
        for (horizon, (_, length)) in HORIZONS.iter().enumerate() {
            self.due.push(Reverse((ts + length, at, horizon)));
        }
        self.fills.push(Observed {
            ts,
            leg,
            qty: fill.qty,
            price: fill.price,
            index: fill.index,
            increases,
            base: fill.index,
            markouts: [None; HORIZONS.len()],
            settled: [None; HORIZONS.len()],
        });
    }

    /// Marks each horizon due by `now` as the engine marks a fill's markout: against the market's index at this
    /// command, which a market that cannot deal holds back for the toxicity horizon, after which the horizon has
    /// no markout.
    fn settle(&mut self, engine: &Engine, now: Millis) {
        let mut waiting = Vec::new();
        while let Some(Reverse((due, at, horizon))) = self.due.peek().copied().filter(|Reverse((due, ..))| *due <= now)
        {
            self.due.pop();
            let fill = &mut self.fills[at];
            if now - due > HORIZON_MS {
                fill.markouts[horizon] = Some(Markout::MarketClosed);
                fill.settled[horizon] = Some(now);
                continue;
            }
            let market = self.markets[fill.leg];
            match engine.markout_index(market) {
                Some(index) => {
                    let side = self.legs[fill.leg].side;
                    fill.markouts[horizon] = Some(Markout::Bps(index_markout_bps(side, fill.base, index)));
                    fill.settled[horizon] = Some(now);
                }
                None => waiting.push(Reverse((due, at, horizon))),
            }
        }
        self.due.extend(waiting);
    }

    /// Rescales the base of every fill in `market` with a horizon yet to settle, as a split does the markouts it
    /// holds, from `old` units to `new`.
    /// Error cases:
    /// - a base scales to zero or past what a `Fixed` holds
    fn rescale(&mut self, market: MarketId, old: u32, new: u32) -> anyhow::Result<()> {
        let (old, new) = (Fixed::from_raw(old.into()), Fixed::from_raw(new.into()));
        for fill in &mut self.fills {
            if self.markets[fill.leg] == market && fill.markouts.contains(&None) {
                let scaled =
                    fill.base.checked_mul_div(old, new, Rounding::TowardZero).filter(|base| base.is_positive());
                fill.base = scaled.context("a base rescales to zero or past the largest value")?;
            }
        }
        Ok(())
    }

    /// Notes each leg's market's symbol as of this command, while it is before publication, so the last one before
    /// it stands; a market first listed after publication takes its first.
    fn label(&mut self, engine: &Engine, ts: Millis) {
        for (market, label) in self.markets.iter().zip(&mut self.labels) {
            let Some(listed) = engine.markets().get(market) else { continue };
            if (label.is_none() || ts < self.window.published) && label.as_deref() != Some(&listed.spec.symbol) {
                *label = Some(listed.spec.symbol.clone());
            }
        }
    }

    pub(super) fn market_of(&self, leg: usize) -> MarketId {
        self.markets[leg]
    }

    /// The leg's market's symbol as `label` notes it, once the log has listed the market.
    pub(super) fn label_of(&self, leg: usize) -> Option<&str> {
        self.labels[leg].as_deref()
    }

    pub(super) fn legs(&self) -> &[Leg] {
        self.legs
    }

    /// The report, once the whole log has been observed.
    /// Error cases:
    /// - the log holds no command, a leg names a market it never lists, or its commands do not hold the publication
    pub(super) fn finish(self, engine: &Engine) -> anyhow::Result<Report> {
        if self.extent.is_none() {
            bail!("the log holds no command");
        }
        if let Some(missing) = self.labels.iter().position(Option::is_none) {
            bail!("the log lists no market {}", self.markets[missing]);
        }
        let extent = self.extent.expect("checked above");
        ensure_holds(extent.first_ts, extent.last_ts, self.window.published)?;
        Ok(report::assemble(&self, engine))
    }
}
