//! The engine lists binaries itself: the next ladder of each expiry kind of each underlying, once the underlying has
//! an index and a volatility level that still prices.

use chrono::{TimeZone, Utc};

use super::{
    BINARY_ID_BASE, BinaryExpiry, BinaryListed, BinarySpec, BinaryUnderlying, ExpiryKind, FrozenModel, Ladder,
    SettlementWindow, daily_step, grid_strikes, listing_deviation, next_expiry, rungs_each_side, weekly_ladder,
};
use crate::Fixed;
use crate::engine::{Engine, MarketState};
use crate::event::{Event, Events};
use crate::market::MarketSpec;
use crate::merkle::Relaid;
use crate::notes::NOTES_MARKET;
use crate::protocol::ProtocolVersion;
use crate::types::{AssetClass, MarketId, Millis};

/// The most strikes one ladder may hold, and the most binary markets that may be listed at once.
pub const MAX_LADDER_STRIKES: usize = 64;
pub const MAX_LISTED: usize = 2_000;

impl Engine {
    /// Whether `id` is in the range the engine lists binaries at.
    pub(crate) fn in_binary_range(&self, id: MarketId) -> bool {
        (BINARY_ID_BASE..NOTES_MARKET).contains(&id)
    }

    /// Refuses a notice for `market` when it is a binary, whose terms are frozen at its listing by the engine.
    /// Error cases:
    /// - a market that is a binary
    pub(crate) fn refuse_binary_notice(&self, market: MarketId) -> Result<(), String> {
        match self.markets.get(&market) {
            Some(listed) if listed.spec.binary.is_some() => {
                Err("the engine lists binaries itself, so a notice names none of them".into())
            }
            _ => Ok(()),
        }
    }

    /// The id of the frozen model equal to the one the parameters now hold for `underlying`, taking a new id when none is.
    fn intern_model(&mut self, underlying: MarketId) -> u32 {
        let params = self.binary_params().expect("a ladder lists under parameters");
        let terms = params.underlying(underlying).expect("a ladder lists for a named underlying");
        let model = FrozenModel {
            price_tick_bps: params.price_tick_bps,
            underlying: BinaryUnderlying { expiries: Vec::new(), ..terms.clone() },
        };
        if let Some((id, _)) = self.binaries.models.iter().find(|(_, held)| **held == model) {
            return *id;
        }
        let id = self.binaries.next_model;
        self.binaries.next_model += 1;
        self.binaries.models.insert(id, model);
        self.record_relaid(Relaid::Model(id));
        id
    }

    /// The next id from the counter that no market holds, below the notes' market: a market an operator listed there
    /// before `V107` is left as it is. `None` when the ids run out.
    fn free_binary_id(&self) -> Option<MarketId> {
        (self.binaries.next_offset..)
            .map_while(|offset| BINARY_ID_BASE.checked_add(offset).filter(|id| *id < NOTES_MARKET))
            .find(|id| !self.markets.contains_key(id))
    }

    /// The first expiry of `kind` a bet listed now can still trade to: its cut-off is ahead.
    fn tradable_expiry(&self, kind: ExpiryKind, terms: &BinaryExpiry) -> Millis {
        let mut expiry = next_expiry(kind, self.now);
        while expiry - terms.cutoff_ms <= self.now {
            expiry = next_expiry(kind, expiry);
        }
        expiry
    }

    /// Lists, for each underlying and expiry kind the parameters name, the ladder expiring at the first expiry that
    /// can still trade, once none is listed for it and the underlying has an index and a volatility level in force.
    /// A ladder is fixed for its life; a weekly's lists with the daily step its week's dailies then keep.
    pub(crate) fn list_binaries(&mut self, events: &mut Events) {
        let Some(params) = self.binary_params().cloned() else { return };
        for terms in &params.underlyings {
            let level = self.binaries.levels.get(&terms.market).filter(|level| level.fresh(terms, self.now));
            let Some(level_bps) = level.map(|level| level.level_bps) else { continue };
            let Some(spot) = self.binary_spot(terms.market) else { continue };
            let plain = self.markets.get(&terms.market).is_some_and(|market| {
                market.spec.is_plain()
                    && market.spec.quote_currency().is_usd()
                    && !matches!(market.spec.asset_class(), AssetClass::Equity | AssetClass::Index)
            });
            if !plain {
                continue;
            }
            // The weekly first, as it sets the daily step the week's dailies keep.
            for kind in [ExpiryKind::Weekly, ExpiryKind::Daily] {
                let Some(expiry_terms) = terms.expiry(kind) else { continue };
                let expiry_ms = self.tradable_expiry(kind, expiry_terms);
                let listed = self.binaries.listed_until.get(&terms.market).and_then(|until| until.get(&kind));
                if listed.is_some_and(|listed| *listed >= expiry_ms) {
                    continue;
                }
                let Some(ladder) = self.ladder_for(terms, kind, spot, level_bps, expiry_ms) else { continue };
                self.list_ladder(terms.market, kind, expiry_terms, expiry_ms, &ladder, events);
            }
        }
    }

    /// The ladder of `kind` expiring at `expiry_ms`, listed now, and the daily step recorded for the week when it is a
    /// weekly. `None` where the maths refuses or the ladder is longer than the engine lists.
    fn ladder_for(
        &mut self,
        terms: &BinaryUnderlying,
        kind: ExpiryKind,
        spot: Fixed,
        level_bps: i64,
        expiry_ms: Millis,
    ) -> Option<Ladder> {
        let daily = terms.expiry(ExpiryKind::Daily)?;
        let deviation = listing_deviation(terms, level_bps, self.now, expiry_ms).ok()?;
        let ladder = match kind {
            ExpiryKind::Weekly => {
                let daily_expiry = self.tradable_expiry(ExpiryKind::Daily, daily);
                let daily_deviation = listing_deviation(terms, level_bps, self.now, daily_expiry).ok()?;
                let step = daily_step(daily, daily_deviation, spot).ok()?;
                let weekly = terms.expiry(ExpiryKind::Weekly)?;
                let ladder = weekly_ladder(daily, weekly, deviation, spot, step).ok()?;
                self.binaries.week_steps.insert(terms.market, step);
                ladder
            }
            ExpiryKind::Daily => {
                let step = match self.binaries.week_steps.get(&terms.market) {
                    Some(step) => *step,
                    None => daily_step(daily, deviation, spot).ok()?,
                };
                let rungs = rungs_each_side(daily, deviation, spot, step).ok()?;
                Ladder { step, strikes: grid_strikes(spot, step, Fixed::ZERO, rungs) }
            }
        };
        (ladder.strikes.len() <= MAX_LADDER_STRIKES).then_some(ladder)
    }

    /// Lists a market for each strike of `ladder`, each a copy of the underlying's listing with its binary terms.
    fn list_ladder(
        &mut self,
        underlying: MarketId,
        kind: ExpiryKind,
        terms: &BinaryExpiry,
        expiry_ms: Millis,
        ladder: &Ladder,
        events: &mut Events,
    ) {
        let base = self.markets[&underlying].spec.clone();
        let listed = self.markets.values().filter(|market| market.spec.binary_underlying().is_some()).count();
        let tag = match kind {
            ExpiryKind::Daily => 'D',
            ExpiryKind::Weekly => 'W',
        };
        let date = Utc.timestamp_millis_opt(expiry_ms).single().map(|time| time.format("%Y%m%d").to_string());
        let model = self.intern_model(underlying);
        let mut added = 0;
        for strike in &ladder.strikes {
            let Some(id) = self.free_binary_id() else { return };
            if listed + added >= MAX_LISTED {
                break;
            }
            let spec = MarketSpec {
                id,
                symbol: format!("{}-{}-{tag}-{strike}", base.symbol, date.as_deref().unwrap_or("0")),
                contracts: Vec::new(),
                weekend_margin_bps: 0,
                knock_out: None,
                option: None,
                guaranteed_stop: None,
                // A binary takes no venue quote, so names none of its underlying's sources.
                sources: Vec::new(),
                binary: Some(BinarySpec {
                    underlying,
                    kind,
                    strike: *strike,
                    expiry_ms,
                    terms: Box::new(terms.clone()),
                    model,
                }),
                ..base.clone()
            };
            if spec.validate().is_err() {
                continue;
            }
            self.binaries.next_offset = id - BINARY_ID_BASE + 1;
            self.markets.insert(id, MarketState::new(spec));
            events.push(Event::BinaryListed(BinaryListed { market: id, underlying, kind, strike: *strike, expiry_ms }));
            added += 1;
        }
        self.binaries.listed_until.entry(underlying).or_default().insert(kind, expiry_ms);
        // From `V114` a ladder that lists no strike counts no window, which nothing would settle.
        if added > 0 || self.protocol_version < ProtocolVersion::V114 {
            let window = SettlementWindow::starting(expiry_ms - terms.settlement_window_ms, terms.settlement_window_ms);
            self.binaries
                .windows
                .entry(underlying)
                .or_default()
                .entry(expiry_ms)
                .or_default()
                .entry(kind)
                .or_insert(window);
        }
        self.mark_binaries(underlying);
    }
}
