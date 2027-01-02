//! A trailing stop, from `V96`: the position's stop loss as a trail of `bps` basis points of the best
//! index mid since it attached, which the market's record prices give (`TrailPeaks`).
//!
//! A long's stop sits `bps` below the highest mid since it attached and a short's `bps` above the
//! lowest, the distance rounded up, and never moves against the position. It fires as a fixed stop
//! loss does, when the closing price of the whole position reaches it (`trigger`). A request or an
//! order names a trail at least the market's minimum level distance in bps and at most
//! `MAX_TRAIL_BPS`, whose first stop lies that distance beyond the closing price it is set against
//! (`check_trail`), and a market holds at most `MAX_TRAILS_PER_MARKET` and `MAX_PEAKS_PER_SIDE` record prices.

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::Engine;
use crate::event::Reject;
use crate::fixed::Rounding;
use crate::levels::keys::{buy_reach, sell_reach};
use crate::levels::{LevelKind, MAX_PEAKS_PER_SIDE, PositionLevels};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId};

/// The widest a trail may be, in bps of the best.
pub const MAX_TRAIL_BPS: i64 = 5_000;

/// The trailing stops a market holds at most, a safety bound on what a price visits until the
/// benchmarks set it.
pub const MAX_TRAILS_PER_MARKET: u32 = 100_000;

/// Why a trail named by a fill could not attach: the market holds the most it may, or the fill's index gives
/// it a first stop that is no valid price.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrailRefused {
    Full,
    Unpriceable,
}

/// A position's trailing stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Trail {
    /// How far below the best a long's stop sits, or above a short's, in bps of the best.
    pub bps: i64,
    /// Where the stop attached in its market's record prices: zero for a trail a request or an order
    /// names and has not attached.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub since: u64,
    /// Whether the position is long, set when the trail attaches.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub long: bool,
}

/// Whether `since` is zero, for the encoding to leave a trail that has not attached without one.
fn is_zero(since: &u64) -> bool {
    *since == 0
}

impl Trail {
    /// A trail of `bps` named by a request or an order, not yet attached.
    pub fn named(bps: i64) -> Self {
        Trail { bps, since: 0, long: false }
    }

    /// Whether the trail has attached to its market's record prices.
    pub fn attached(&self) -> bool {
        self.since != 0
    }

    /// The stop `best` gives: `bps` below it for a long, above it for a short.
    pub fn stop(&self, best: Fixed) -> Fixed {
        stop_at(self.long, best, self.bps)
    }
}

/// The stop a trail of `bps` has at `best`, for a long position when `long`.
pub fn stop_at(long: bool, best: Fixed, bps: i64) -> Fixed {
    let distance = best.mul_bps_rounded(bps, Rounding::Up);
    if long { best - distance } else { best + distance }
}

/// The index mid a mid must be at or below (a long's stop) or at or above (a short's) for a close at
/// that mid to be able to reach `level`, the bound `keys` gives levels: no valid mid past it fires.
/// With no ceiling to bound a close's spread, every mid.
pub(crate) fn trail_reach(long: bool, level: Fixed, ceiling: Option<i64>) -> Fixed {
    let Some(bps) = ceiling else { return if long { Fixed::MAX_INPUT } else { Fixed::from_raw(1) } };
    let tenths = bps.saturating_mul(10);
    let raw = if long {
        (sell_reach(level.raw() + 2, tenths) - 1).min(Fixed::MAX_INPUT.raw())
    } else {
        buy_reach(level.raw() - 1, tenths).max(1)
    };
    Fixed::from_raw(raw)
}

impl Engine {
    /// The index mid a trail attaches at and a new trail is measured from: the live index, or the market's
    /// last mark while it cannot trade.
    pub(crate) fn trail_mid(&self, market: MarketId) -> Option<Fixed> {
        self.trigger_mid(market).or(self.markets[&market].mark)
    }

    /// From `V96`, the stop `account`'s trailing stop in `market` stands at now: `None` without one.
    pub fn trailing_stop(&self, account: AccountId, market: MarketId) -> Option<Fixed> {
        let trail = self.accounts.get(&account)?.levels.get(&market)?.trail?;
        self.trail_stop(market, trail)
    }

    /// The stop `trail` gives now, from the best index mid since it attached.
    pub(crate) fn trail_stop(&self, market: MarketId, trail: Trail) -> Option<Fixed> {
        self.markets[&market].trail_peaks.best(trail.long, trail.since).map(|best| trail.stop(best))
    }

    /// The price `levels`' stop loss or trail stands at in `market`.
    pub(crate) fn stop_loss_level(&self, market: MarketId, levels: &PositionLevels) -> Option<Fixed> {
        levels.stop_loss.or_else(|| levels.trail.and_then(|trail| self.trail_stop(market, trail)))
    }

    /// The price of `levels`' `kind` level in `market`, a trail's stop included.
    pub(crate) fn level_price(&self, market: MarketId, levels: &PositionLevels, kind: LevelKind) -> Option<Fixed> {
        match kind {
            LevelKind::TakeProfit => levels.take_profit,
            LevelKind::StopLoss => self.stop_loss_level(market, levels),
        }
    }

    /// Checks `bps` is a trail `market` takes: from `V96`, from its minimum level distance to
    /// `MAX_TRAIL_BPS`.
    /// Error cases:
    /// - before `V96`
    /// - `bps` outside that range, or a market with no minimum level distance
    pub(crate) fn check_trail_bounds(&self, market: MarketId, bps: i64) -> Result<(), Reject> {
        if self.protocol_version < ProtocolVersion::V96 {
            return Err(Reject::TrailsUnsupported);
        }
        let Some(min_bps) = self.markets[&market].spec.min_level_distance_bps() else {
            return Err(Reject::InvalidOrder { reason: "the market names no minimum level distance".into() });
        };
        if !(min_bps..=MAX_TRAIL_BPS).contains(&bps) {
            return Err(Reject::TrailOutOfRange { bps, min_bps, max_bps: MAX_TRAIL_BPS });
        }
        Ok(())
    }

    /// Checks a trail of `bps` may be set on a position, long when `long`, measured from `reference`, the
    /// closing price it triggers on, with `mid` its first best.
    /// Error cases:
    /// - before `V96`
    /// - `bps` outside the market's minimum level distance to `MAX_TRAIL_BPS`
    /// - a first stop outside the input bound, or less than that distance beyond `reference`
    /// - the market already holding `MAX_TRAILS_PER_MARKET` trailing stops, unless `replaces` one, or its record
    ///   prices `MAX_PEAKS_PER_SIDE` entries on the side with none for the stop to take the place of
    pub(crate) fn check_trail(
        &self,
        market: MarketId,
        bps: i64,
        long: bool,
        reference: Fixed,
        mid: Fixed,
        replaces: bool,
    ) -> Result<(), Reject> {
        self.check_trail_bounds(market, bps)?;
        let peaks = &self.markets[&market].trail_peaks;
        if !replaces && peaks.held() >= MAX_TRAILS_PER_MARKET {
            return Err(Reject::TooManyTrails { max: MAX_TRAILS_PER_MARKET });
        }
        if !peaks.takes(long, mid) {
            return Err(Reject::TooManyTrails { max: MAX_PEAKS_PER_SIDE as u32 });
        }
        let first = stop_at(long, mid, bps);
        if !first.is_valid_input() {
            return Err(Reject::InvalidOrder { reason: "level out of range".into() });
        }
        let levels = PositionLevels { stop_loss: Some(first), ..PositionLevels::default() };
        self.check_level_distances(market, levels, long, reference)
    }

    /// Why a trail of `bps` on a position long when `long` cannot attach to `market` at `mid`, as an account
    /// that holds `replaces` a trail now would find: `settle_trail`'s one rule, which `trail_would_attach` reads.
    fn trail_refusal(
        &self,
        market: MarketId,
        bps: i64,
        long: bool,
        mid: Fixed,
        replaces: bool,
    ) -> Option<TrailRefused> {
        let peaks = &self.markets[&market].trail_peaks;
        if (!replaces && peaks.held() >= MAX_TRAILS_PER_MARKET) || !peaks.takes(long, mid) {
            return Some(TrailRefused::Full);
        }
        (!stop_at(long, mid, bps).is_valid_input()).then_some(TrailRefused::Unpriceable)
    }

    /// Whether a new trail of `bps` on a position long when `long` would attach to `market` now, for an account
    /// holding none.
    pub(crate) fn trail_would_attach(&self, market: MarketId, bps: i64, long: bool) -> bool {
        self.trail_mid(market).is_some_and(|mid| self.trail_refusal(market, bps, long, mid, false).is_none())
    }

    /// Settles `account`'s trail in `market` from `held` to `named`, for a position long when `long`: a
    /// named trail of the bps held keeps the held one, any other attaches at the market's index and
    /// releases the held one. `Err` when the trail cannot attach, with nothing released.
    pub(crate) fn settle_trail(
        &mut self,
        account: AccountId,
        market: MarketId,
        long: bool,
        held: Option<Trail>,
        named: Option<Trail>,
    ) -> Result<Option<Trail>, TrailRefused> {
        match (held, named) {
            (Some(held), Some(named)) if named.bps == held.bps => Ok(Some(held)),
            (held, None) => {
                held.inspect(|held| self.release_trail(account, market, *held));
                Ok(None)
            }
            (held, Some(named)) => {
                // Replacing a held trail takes no place, so only a new one meets the cap, before any is released.
                let mid = self.trail_mid(market).expect("a trail is checked against the market's price");
                if let Some(refused) = self.trail_refusal(market, named.bps, long, mid, held.is_some()) {
                    return Err(refused);
                }
                held.inspect(|held| self.release_trail(account, market, *held));
                Ok(Some(self.attach_trail(account, market, long, named.bps, mid)))
            }
        }
    }

    /// Attaches `account`'s trail of `bps` in `market` to the record prices at `mid`.
    fn attach_trail(&mut self, account: AccountId, market: MarketId, long: bool, bps: i64, mid: Fixed) -> Trail {
        let merged = self.markets.get_mut(&market).expect("a trail's market exists").trail_peaks.attach(long, mid);
        self.record_peaks(market);
        let ceiling = self.close_spread_ceiling(market);
        if let Some(indexes) = self.hot_indexes.as_mut().filter(|indexes| indexes.levels.built) {
            let best = self.markets[&market].trail_peaks.best(long, merged.seq).expect("attached above");
            let trails = &mut indexes.levels.trails;
            trails.merge(market, long, ceiling, &merged, best);
            trails.add(market, long, ceiling, merged.seq, best, (bps, account));
        }
        Trail { bps, since: merged.seq, long }
    }

    /// Releases `account`'s `trail` in `market`: its entry in the record prices and its place in the index.
    pub(crate) fn release_trail(&mut self, account: AccountId, market: MarketId, trail: Trail) {
        let released = self
            .markets
            .get_mut(&market)
            .expect("a trail's market exists")
            .trail_peaks
            .release(trail.long, trail.since);
        self.record_peaks(market);
        if let (Some(seq), Some(indexes)) = (released, self.hot_indexes.as_mut().filter(|indexes| indexes.levels.built))
        {
            indexes.levels.trails.remove(market, trail.long, seq, (trail.bps, account));
        }
    }

    /// From `V96`, takes the live index in as a new mid of `market`'s trailing stops, moving each side's best
    /// where it beats it. Nothing moves while the market cannot trade.
    pub(crate) fn observe_trails(&mut self, market: MarketId) {
        if self.protocol_version < ProtocolVersion::V96 {
            return;
        }
        let Some(mid) = self.trigger_mid(market) else { return };
        let peaks = &self.markets[&market].trail_peaks;
        let beaten = |long: bool| {
            peaks
                .side(long)
                .last_key_value()
                .is_some_and(|(_, top)| if long { mid >= top.price } else { mid <= top.price })
        };
        let sides: Vec<bool> = [true, false].into_iter().filter(|long| beaten(*long)).collect();
        if sides.is_empty() {
            return;
        }
        let ceiling = self.close_spread_ceiling(market);
        for long in sides {
            let moved = self.markets.get_mut(&market).expect("checked above").trail_peaks.observe(long, mid);
            if moved.is_some() {
                self.record_peaks(market);
            }
            if let (Some(merged), Some(indexes)) =
                (moved, self.hot_indexes.as_mut().filter(|indexes| indexes.levels.built))
            {
                indexes.levels.trails.merge(market, long, ceiling, &merged, mid);
            }
        }
    }

    /// Keys `market`'s trailing stops at its close-spread ceiling in force.
    pub(crate) fn sync_market_trails(&mut self, market: MarketId) {
        self.untracked(|engine| engine.sync_market_trails_upkeep(market));
    }

    /// `sync_market_trails`'s work, which runs untracked.
    fn sync_market_trails_upkeep(&mut self, market: MarketId) {
        let ceiling = self.close_spread_ceiling(market);
        if let Some(indexes) = self.hot_indexes.as_mut().filter(|indexes| indexes.levels.built) {
            indexes.levels.trails.set_ceiling(market, ceiling);
        }
    }

    /// Indexes every trailing stop in state, as a rebuild does.
    pub(crate) fn index_all_trails(&mut self) {
        self.index_trails(None);
    }

    /// Indexes again the trailing stops of `market`, whose record prices a split scaled.
    pub(crate) fn index_market_trails(&mut self, market: MarketId) {
        if self.protocol_version < ProtocolVersion::V96 {
            return;
        }
        if let Some(indexes) = self.hot_indexes.as_mut().filter(|indexes| indexes.levels.built) {
            indexes.levels.trails.clear_market(market);
            self.index_trails(Some(market));
        }
    }

    /// Indexes `account`'s trailing stop in `market`, if it holds one, at the entry of the market's record prices
    /// that covers it, as a rebuild does; a stop already indexed there stays as it is.
    pub(crate) fn index_account_trail(&mut self, account: AccountId, market: MarketId) {
        self.untracked(|engine| engine.index_account_trail_upkeep(account, market));
    }

    /// Takes `account`'s trailing stop in `market`, if it holds one, out of the trail index, at the entry of the
    /// market's record prices that covers it now.
    pub(crate) fn unindex_account_trail(&mut self, account: AccountId, market: MarketId) {
        self.untracked(|engine| engine.unindex_account_trail_upkeep(account, market));
    }

    /// `unindex_account_trail`'s work, which runs untracked.
    fn unindex_account_trail_upkeep(&mut self, account: AccountId, market: MarketId) {
        if self.protocol_version < ProtocolVersion::V96 || !self.level_index_built() {
            return;
        }
        let held = self.accounts.get(&account).and_then(|acct| acct.levels.get(&market)).and_then(|l| l.trail);
        let Some(trail) = held else { return };
        let Some((seq, _)) = self.markets[&market].trail_peaks.covering(trail.long, trail.since) else { return };
        let trails = &mut self.hot_indexes.as_mut().expect("checked above").levels.trails;
        trails.remove(market, trail.long, seq, (trail.bps, account));
    }

    /// `index_account_trail`'s work, which runs untracked.
    fn index_account_trail_upkeep(&mut self, account: AccountId, market: MarketId) {
        if self.protocol_version < ProtocolVersion::V96 || !self.level_index_built() {
            return;
        }
        let Some(trail) = self.accounts.get(&account).and_then(|acct| acct.levels.get(&market)).and_then(|l| l.trail)
        else {
            return;
        };
        let ceiling = self.close_spread_ceiling(market);
        // A split under way drops a stop whose entry its scaling lost only as it scales the stop's account.
        let Some((seq, peak)) = self.markets[&market].trail_peaks.covering(trail.long, trail.since) else { return };
        let trails = &mut self.hot_indexes.as_mut().expect("checked above").levels.trails;
        trails.add(market, trail.long, ceiling, seq, peak.price, (trail.bps, account));
    }

    fn index_trails(&mut self, only: Option<MarketId>) {
        let held: Vec<(AccountId, MarketId, Trail)> = self
            .accounts
            .iter()
            .flat_map(|(account, acct)| {
                let trails = acct.levels.given().filter(|(market, _)| only.is_none_or(|only| **market == only));
                trails.filter_map(|(market, levels)| levels.trail.map(|trail| (*account, *market, trail)))
            })
            .collect();
        for (account, market, trail) in held {
            let ceiling = self.close_spread_ceiling(market);
            let peaks = &self.markets[&market].trail_peaks;
            // A split under way drops a stop whose entry its scaling lost only as it scales the stop's account, and the
            // split indexes its market again once it has dropped them all.
            let Some((seq, peak)) = peaks.covering(trail.long, trail.since) else { continue };
            let trails = &mut self.hot_indexes.as_mut().expect("built before the levels").levels.trails;
            trails.add(market, trail.long, ceiling, seq, peak.price, (trail.bps, account));
        }
    }
}

impl Engine {
    fn sync_market_trails_all(&mut self) {
        let ids: Vec<MarketId> = self.markets.keys().copied().collect();
        ids.into_iter().for_each(|market| self.sync_market_trails(market));
    }

    /// Whether the trail index is what a rebuild from state gives, and holds every stop the markets count once: a
    /// check for tests, which cannot reach the index.
    #[doc(hidden)]
    pub fn trails_match_rebuild(&mut self) -> bool {
        self.sync_market_trails_all();
        let Some(kept) = self.hot_indexes.as_ref().map(|indexes| indexes.levels.trails.snapshot()) else { return true };
        let held = self.hot_indexes.take();
        self.hot_indexes = Some(Default::default());
        self.index_all_levels();
        let rebuilt = self.hot_indexes.as_ref().map(|indexes| indexes.levels.trails.snapshot());
        self.hot_indexes = held;
        let stops: u32 = self.markets.values().map(|market| market.trail_peaks.held()).sum();
        rebuilt.as_ref() == Some(&kept) && stops as usize == kept.len()
    }
}

#[cfg(test)]
impl Engine {
    /// Test-only: checks the trail index holds each account's trail at the entry that covers it, and every
    /// group's key is the one its tightest stop gives, and that a rebuild from state gives the same index.
    pub(crate) fn assert_trails_indexed(&mut self) {
        self.sync_market_trails_all();
        let kept = self.hot_indexes.as_ref().expect("built").levels.trails.snapshot();
        let held = self.hot_indexes.take();
        self.hot_indexes = Some(Default::default());
        self.index_all_levels();
        let rebuilt = self.hot_indexes.as_ref().expect("built").levels.trails.snapshot();
        self.hot_indexes = held;
        assert_eq!(kept, rebuilt, "the trail index is what a rebuild gives");
        let stops: u32 = self.markets.values().map(|market| market.trail_peaks.held()).sum();
        assert_eq!(stops as usize, kept.len(), "every counted stop is indexed once");
    }
}
