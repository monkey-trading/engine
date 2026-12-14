//! Recording: what each applied command adds to the series, the activity and the snapshot.

use std::collections::BTreeMap;

use engine_core::event::{Event, Fill};
use engine_core::fixed::Rounding;
use engine_core::staking::UsdcUnits;
use engine_core::types::{MarketId, Millis};
use engine_core::{Engine, Fixed};

use crate::history::derived::Derived;
use crate::stats::activity::{Entry, Kind, id};
use crate::stats::background::{self, Background};
use crate::stats::distributions::{EpochClose, OperatorShare, Skipped};
use crate::stats::series::{Amount, Metric, SeriesStore, from_raw, from_units};
use crate::stats::snapshot::{self, Snapshot};
use crate::stats::{Begin, Distribution, Inner, Settings, Stats};

/// A base unit count as a series value.
fn units(amount: u128) -> Amount {
    from_units(amount)
}

/// What an epoch close has allocated so far in its command.
#[derive(Default)]
struct CloseSoFar {
    stakers_usdc_units: u128,
    stakers: u64,
    operator_shares: Vec<OperatorShare>,
    skipped: Option<Skipped>,
}

/// The USD notional of a fill, or `None` for a fill the market's current currency cannot value. A fill
/// carries the FX index of the currency it executed in, and none for USD, so a market whose
/// currency changed later in the same command disagrees with it and is left out rather than
/// valued at a currency the fill did not use.
fn fill_usd(engine: &Engine, fill: &Fill) -> Option<Fixed> {
    let currency = engine.markets().get(&fill.market)?.spec.quote_currency;
    (currency.is_usd() == fill.fx_index.is_none())
        .then(|| currency.to_usd(fill.qty.abs().mul_rounded(fill.price, Rounding::Down), fill.fx_index, Rounding::Down))
}

impl Stats {
    /// Records command `ts` just applied to `engine`, which produced `events`, for a test; production records through `observe_derived`.
    #[cfg(test)]
    pub(crate) fn observe(&self, engine: &Engine, ts: Millis, events: &[Event]) {
        self.observe_derived(engine, ts, events, None);
    }

    /// Records command `ts` just applied to `engine`, which produced `events` and derived `derived`, the rows a
    /// rollover's financing is summed from by market: none for a command that derived none.
    pub(crate) fn observe_derived(&self, engine: &Engine, ts: Millis, events: &[Event], derived: Option<&Derived>) {
        // The sums are a pass over every row of a rollover, so they are taken before the lock.
        let rollovers = rollover_sums(derived);
        self.lock().observe(&self.settings, engine, ts, events, &rollovers);
    }
}

/// What each market's clients net-paid at each rollover a command logged, by the event's index: the sum of the
/// rollover's derived rows, in raw `Fixed`. A rollover whose rows are not at hand sums to nothing.
fn rollover_sums(derived: Option<&Derived>) -> BTreeMap<usize, BTreeMap<MarketId, i128>> {
    let Some(derived) = derived else { return BTreeMap::new() };
    derived
        .aggregates
        .iter()
        .map(|aggregate| {
            let mut sums: BTreeMap<MarketId, i128> = BTreeMap::new();
            for row in derived.rows_of(aggregate) {
                let sum = sums.entry(row.market).or_insert(0);
                *sum = sum.saturating_add(row.amount.raw());
            }
            (aggregate.index as usize, sums)
        })
        .collect()
}

impl Inner {
    fn observe(
        &mut self,
        settings: &Settings,
        engine: &Engine,
        ts: Millis,
        events: &[Event],
        rollovers: &BTreeMap<usize, BTreeMap<MarketId, i128>>,
    ) {
        let seq = engine.last_seq().unwrap_or(0);
        self.financing_begin.get_or_insert(Begin { ts, seq });
        let first = self.begin.is_none();
        if first {
            self.begin = Some(Begin { ts, seq });
            self.next_scan = Some(ts.saturating_add(settings.interval_ms));
            self.next_light = Some(ts.saturating_add(settings.light_interval_ms));
        }
        self.turns.observe(seq, ts, events);
        let mut stake_moved = false;
        let queued = engine.withdrawal_cash().is_some();
        // Allocations of the period the command closes: MONKEY base units, and the weight they share.
        let mut periods: BTreeMap<u64, (Amount, Amount)> = BTreeMap::new();
        // What the command's next epoch close allocated before its closing event says so; from V83 one
        // command can close several, each after the one before.
        let mut close = CloseSoFar::default();
        for (index, event) in events.iter().enumerate() {
            match event {
                Event::Fill(fill) => {
                    if let Some(usd) = fill_usd(engine, fill) {
                        self.series.add(Metric::Volume, Some(fill.market), ts, from_raw(usd.raw()));
                        self.series.add(Metric::Volume, None, ts, from_raw(usd.raw()));
                    }
                }
                // Before `V80` each charge is its own event, at the command's time.
                Event::Financing { market, amount, .. } => {
                    self.series.add(Metric::Financing, Some(*market), ts, from_raw(amount.raw()));
                }
                Event::FinancingApplied { at, .. } => {
                    for (market, raw) in rollovers.get(&index).into_iter().flatten() {
                        self.series.add(Metric::Financing, Some(*market), *at, from_raw(*raw));
                    }
                }
                Event::WithdrawalQueued { amount, .. } => self.queue_total += *amount,
                // From V22 every approval takes its amount from the queue.
                Event::WithdrawalApproved { amount, .. } if queued => self.queue_total -= *amount,
                Event::Staked { account, amount }
                | Event::Unstaked { account, amount }
                | Event::Slashed { account, amount } => {
                    let staked = matches!(event, Event::Staked { .. });
                    stake_moved = true;
                    self.staked = if staked {
                        self.staked.saturating_add(amount.0)
                    } else {
                        self.staked.saturating_sub(amount.0)
                    };
                    let kind = match event {
                        Event::Staked { .. } => Kind::Stake,
                        Event::Unstaked { .. } => Kind::Unstake,
                        _ => Kind::Slash,
                    };
                    self.activity.push(Entry {
                        id: id(seq, index),
                        seq,
                        ts,
                        kind,
                        account: *account,
                        amount: *amount,
                        period: None,
                    });
                }
                Event::EmissionAllocated { account, period, weight, amount } => {
                    let sums = periods.entry(*period).or_default();
                    sums.0 = sums.0.saturating_add(units(amount.0));
                    sums.1 = sums.1.saturating_add(from_raw(weight.raw()));
                    self.activity.push(Entry {
                        id: id(seq, index),
                        seq,
                        ts,
                        kind: Kind::LossClose,
                        account: *account,
                        amount: *amount,
                        period: Some(*period),
                    });
                }
                Event::EmissionPeriodClosed { period, .. } => {
                    if let Some((amount, weight)) = periods.remove(period) {
                        let ended = engine.emissions().map_or(ts, |e| e.schedule.period_end(*period));
                        self.series.ratio(Metric::MonkeyPerLoss, ended, amount, weight);
                    }
                }
                Event::DistributionEpochsSkipped { first, last } => {
                    close.skipped = Some(Skipped { first: *first, last: *last })
                }
                Event::DistributionAllocated { amount, .. } => {
                    close.stakers_usdc_units = close.stakers_usdc_units.saturating_add(amount.0);
                    close.stakers += 1;
                }
                Event::OperatorShareAllocated { account, amount, .. } => {
                    close.operator_shares.push(OperatorShare { account: *account, amount: *amount });
                }
                Event::DistributionEpochClosed { epoch, nav, floor, excess, allocated, awarded } => {
                    let closed_ms = engine.staking().map_or(ts, |s| s.config.epoch_end(*epoch));
                    let close = std::mem::take(&mut close);
                    self.distributions.push(EpochClose {
                        epoch: *epoch,
                        close_seq: seq,
                        close_ms: ts,
                        ended_ms: closed_ms,
                        nav: *nav,
                        floor: *floor,
                        excess_usdc_units: *excess,
                        allocated_usdc_units: *allocated,
                        awarded_usdc_units: *awarded,
                        stakers_usdc_units: UsdcUnits(close.stakers_usdc_units),
                        stakers: close.stakers,
                        operator_shares: close.operator_shares,
                        skipped: close.skipped,
                    });
                    self.series.add(Metric::DistributedPerEpoch, None, closed_ms, units(allocated.0));
                    self.distribution = Some(Distribution {
                        epoch: *epoch,
                        closed_ms,
                        nav: *nav,
                        floor: *floor,
                        excess: excess.0,
                        allocated: allocated.0,
                    });
                }
                _ => {}
            }
        }
        // The first command seeds the totals from the state it left, whatever its events moved, and so does a
        // carried genesis's last part, whose stakes no stake event moved.
        let carried = events.iter().any(|event| matches!(event, Event::StateCarried(_)));
        if first || carried {
            self.refresh_queue(engine);
            self.refresh_stakers(engine);
        } else if stake_moved {
            // Accounts leave the map when they unstake everything, so its size is the stakers.
            self.stakers = engine.staked_balances().len() as u64;
        }
        self.sample_levels(engine, ts);
        // A full scan falls due every `interval_ms` and stands in for the light one due with it; a
        // light scan every `light_interval_ms` after the last scan of either kind.
        if self.next_scan.is_some_and(|due| ts >= due) {
            self.next_scan = Some(ts.saturating_add(settings.interval_ms));
            self.next_light = Some(ts.saturating_add(settings.light_interval_ms));
            self.scan(settings, engine, seq, ts, true);
        } else if self.next_light.is_some_and(|due| ts >= due) {
            self.next_light = Some(ts.saturating_add(settings.light_interval_ms));
            self.scan(settings, engine, seq, ts, false);
        }
    }

    /// Takes the scan due at `seq`: staged for the worker behind that command, or run here when
    /// there is none. A replay with no worker takes the light scan for every one, since nothing serves
    /// them; a member's replica, whose worker scans off its thread, takes them full, so the start it
    /// makes usually finds a full scan to serve.
    fn scan(&mut self, settings: &Settings, engine: &Engine, seq: u64, ts: Millis, full: bool) {
        if let Some(worker) = &mut self.background {
            self.staged.push(worker.scan_job(seq, ts, settings.layout, (full, true)));
            return;
        }
        self.install(snapshot::scan(engine, seq, ts, settings.layout, full && !self.recovering));
    }

    /// Installs the finished background scans, oldest first.
    pub(super) fn collect(&mut self) {
        while let Some(polled) = self.background.as_mut().map(Background::poll) {
            match polled {
                Ok(Some((snapshot, sampled))) => self.take(*snapshot, sampled),
                Ok(None) => break,
                Err(reason) => self.worker_stopped(&reason),
            }
        }
    }

    /// Leaves the scans to the caller's thread from here, for `reason`, with an alert, handing over the records
    /// taken at a checkpoint as they stand, since no scan they wait for comes.
    pub(super) fn worker_stopped(&mut self, reason: &str) {
        self.background = None;
        self.release_captures();
        background::stopped(reason);
    }

    /// Installs `snapshot` if `sampled`, or only serves it, as a recovery's scan, made due by no command, and in
    /// each record taken at a checkpoint that waits for it.
    pub(super) fn take(&mut self, snapshot: Snapshot, sampled: bool) {
        self.complete_captures(&snapshot, sampled);
        if sampled { self.install(snapshot) } else { self.serve(snapshot) }
    }

    /// Serves `snapshot` and samples its long and short at the time it was due.
    pub(super) fn install(&mut self, snapshot: Snapshot) {
        sample_books(&mut self.series, &snapshot);
        self.serve(snapshot);
    }

    /// Serves `snapshot` as the latest scan, and as the latest full one if it is.
    pub(super) fn serve(&mut self, snapshot: Snapshot) {
        if snapshot.full {
            self.full = Some(snapshot.clone());
        }
        self.snapshot = Some(snapshot);
    }

    /// Re-reads the withdrawal queue's total from the engine.
    pub(super) fn refresh_queue(&mut self, engine: &Engine) {
        self.queue_total = engine.withdrawal_queue().map(|request| request.remaining).sum();
    }

    /// Re-reads the total staked and the stakers from the engine.
    pub(super) fn refresh_stakers(&mut self, engine: &Engine) {
        let balances = engine.staked_balances();
        self.staked = balances.values().map(|staked| staked.0).fold(0u128, u128::saturating_add);
        self.stakers = balances.len() as u64;
    }

    /// Samples the levels every command leaves.
    fn sample_levels(&mut self, engine: &Engine, ts: Millis) {
        self.series.level(Metric::Nav, None, ts, from_raw(engine.house_nav().raw()));
        self.series.level(Metric::Cash, None, ts, from_raw(engine.house_cash().raw()));
        self.series.level(Metric::WithdrawalQueue, None, ts, from_raw(self.queue_total.raw()));
        if let Some(emissions) = engine.emissions() {
            self.series.level(Metric::TotalAllocated, None, ts, units(emissions.entitled.0));
        }
        if let Some(staking) = engine.staking() {
            self.series.level(Metric::TotalStaked, None, ts, units(self.staked));
            self.series.level(Metric::CumulativeDistributed, None, ts, units(staking.distributed.0));
        }
    }
}

/// Samples each market's long and short from `snapshot` into `series`, at the time the scan was due.
pub(super) fn sample_books(series: &mut SeriesStore, snapshot: &Snapshot) {
    for (market, book) in &snapshot.markets {
        series.level(Metric::Long, Some(*market), snapshot.ts, from_raw(book.long.usd.raw()));
        series.level(Metric::Short, Some(*market), snapshot.ts, from_raw(book.short.usd.raw()));
    }
}
