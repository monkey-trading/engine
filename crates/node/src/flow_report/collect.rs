//! The pass over the log: each command applied, the fills of the report's legs collected as they are booked and
//! each marked at its horizons as the toxicity score marks a fill, against the index the engine holds at the first
//! command stamped at or after the horizon.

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
use super::{HORIZONS, Leg, MarketRef, Window};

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
    resolved: Vec<Option<MarketId>>,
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
    /// - two legs name the same market and direction
    pub(super) fn new(legs: &'a [Leg], window: Window) -> anyhow::Result<Self> {
        for (at, leg) in legs.iter().enumerate() {
            ensure!(!legs[..at].contains(leg), "{leg} is named twice");
        }
        Ok(Self {
            legs,
            window,
            resolved: vec![None; legs.len()],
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
        self.resolve(engine);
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
        let Some(leg) = (0..self.legs.len())
            .find(|&leg| self.resolved[leg] == Some(fill.market) && self.legs[leg].side == fill.side)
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
            let market = self.resolved[fill.leg].expect("a leg with a fill is resolved");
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
            if self.resolved[fill.leg] == Some(market) && fill.markouts.contains(&None) {
                let scaled =
                    fill.base.checked_mul_div(old, new, Rounding::TowardZero).filter(|base| base.is_positive());
                fill.base = scaled.context("a base rescales to zero or past the largest value")?;
            }
        }
        Ok(())
    }

    /// Finds the markets the legs name among those listed so far.
    fn resolve(&mut self, engine: &Engine) {
        for (leg, found) in self.legs.iter().zip(&mut self.resolved) {
            if found.is_some() {
                continue;
            }
            *found = match &leg.market {
                MarketRef::Id(id) => engine.markets().contains_key(id).then_some(*id),
                MarketRef::Symbol(name) => {
                    engine.markets().values().find(|m| &m.spec.symbol == name).map(|m| m.spec.id)
                }
            };
        }
    }

    pub(super) fn market_of(&self, leg: usize) -> Option<MarketId> {
        self.resolved[leg]
    }

    pub(super) fn legs(&self) -> &[Leg] {
        self.legs
    }

    /// The report, once the whole log has been observed.
    /// Error cases:
    /// - the log holds no command, a leg names a market it never lists, or two legs name one market and direction
    pub(super) fn finish(self, engine: &Engine) -> anyhow::Result<Report> {
        if self.extent.is_none() {
            bail!("the log holds no command");
        }
        if let Some(missing) = self.resolved.iter().position(Option::is_none) {
            bail!("the log lists no market {}", self.legs[missing].market);
        }
        let extent = self.extent.expect("checked above");
        ensure!(
            (extent.first_ts..=extent.last_ts).contains(&self.window.published),
            "the log's commands run from {} to {} ms, which does not hold the publication time {}",
            extent.first_ts,
            extent.last_ts,
            self.window.published
        );
        for (at, leg) in self.legs.iter().enumerate() {
            let same = |other: usize| self.resolved[other] == self.resolved[at] && self.legs[other].side == leg.side;
            ensure!(!(0..at).any(same), "{leg} is named twice, by symbol and by id");
        }
        Ok(report::assemble(&self, engine))
    }
}
