//! Binary options (`engine_core::binary`): `GET /v1/binaries`, each underlying's volatility level and the ladders
//! the engine lists on it with every strike's yes and no prices, whether it trades now and what it still takes,
//! and the account read's `binaries`, a holder's contracts as yes or no. A bet is an ordinary signed market order
//! in a strike's market (`POST /v1/orders`), a buy taking yes up or no down at the ask and a sell the other way at
//! the bid. Read from the API's engine copy, which applies only durable batches.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::State;
use engine_core::binary::{BinaryUnderlying, ExpiryKind, MIN_SET_INTERVAL_MS};
use engine_core::types::{AccountId, MarketId, Millis};
use engine_core::{Engine, Fixed};
use serde::Serialize;

use crate::api::{ApiResult, ApiState};

/// The strikes of each underlying's expiries, as `(strike, market)`, by expiry time and kind.
type Listed = BTreeMap<MarketId, BTreeMap<(Millis, ExpiryKind), Vec<(Fixed, MarketId)>>>;

/// What `GET /v1/binaries` returns.
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct BinariesView {
    /// The engine's time the read is as of.
    now_ms: Millis,
    /// The prices' tick, in bps of the 1 USD a contract pays.
    #[serde(skip_serializing_if = "Option::is_none")]
    price_tick_bps: Option<i64>,
    /// The least time a set of a level may come after the last, on the same underlying.
    min_set_interval_ms: Millis,
    underlyings: Vec<UnderlyingView>,
}

/// One underlying's level and ladders.
#[derive(Debug, PartialEq, Serialize)]
struct UnderlyingView {
    market: MarketId,
    symbol: String,
    /// The terms name this underlying's binaries: false once the parameters have dropped it, while the strikes
    /// already listed run to their expiry.
    named: bool,
    /// The operator's volatility level with the staleness and bounds of the model the underlying is quoted under now,
    /// which is the parameters' while they name it and the newest model a listed series froze after; absent until a
    /// level is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    volatility: Option<VolatilityView>,
    /// The least and most a set of the level may take now, from its steps over the minute and the hour and its
    /// bounds; absent while no model names the underlying.
    #[serde(skip_serializing_if = "Option::is_none")]
    vol_range: Option<VolRangeView>,
    expiries: Vec<ExpiryView>,
}

/// An underlying's volatility level, in bps of one (4500 is 45 vol points).
#[derive(Debug, PartialEq, Serialize)]
struct VolatilityView {
    level_bps: i64,
    set_at_ms: Millis,
    /// How long a level prices from the time it is set.
    staleness_ms: Millis,
    /// The least staleness of the models the underlying is quoted under, the current one's and every listed series':
    /// what the level must be refreshed within.
    shortest_staleness_ms: Millis,
    /// Whether it still prices: while it does not, nothing on the underlying trades.
    prices: bool,
    prices_until_ms: Millis,
    floor_bps: i64,
    ceiling_bps: i64,
}

/// What a set of an underlying's level may take now, in bps of one.
#[derive(Debug, PartialEq, Serialize)]
struct VolRangeView {
    min_bps: i64,
    max_bps: i64,
}

/// One expiry's strikes.
#[derive(Debug, PartialEq, Serialize)]
struct ExpiryView {
    kind: ExpiryKind,
    expiry_ms: Millis,
    /// From this time nothing trades until settlement.
    cutoff_ms: Millis,
    /// The window before expiry whose average of the index settles the bets.
    settlement_window_start_ms: Millis,
    settlement_window_ms: Millis,
    strikes: Vec<StrikeView>,
}

/// One strike: the market a bet is ordered in, and its prices in USD a contract.
#[derive(Debug, PartialEq, Serialize)]
struct StrikeView {
    market: MarketId,
    symbol: String,
    strike: Fixed,
    /// The yes contract's prices: a buy of yes pays `ask`, a sale of yes receives `bid`.
    #[serde(skip_serializing_if = "Option::is_none")]
    yes: Option<Side>,
    /// The no contract's: one less the yes price on the other side of the spread.
    #[serde(skip_serializing_if = "Option::is_none")]
    no: Option<Side>,
    /// Whether an order of any side trades now; when not, `reason`, which for `reduce_only` leaves the sale of what
    /// is held.
    tradable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Untradable>,
    /// The most whole contracts a buy of each side takes now under the caps, while the market has a quote and takes
    /// buys; a sale takes no capacity.
    #[serde(skip_serializing_if = "Option::is_none")]
    capacity: Option<CapacityView>,
}

/// A contract's bid, ask and mid.
#[derive(Debug, PartialEq, Serialize)]
struct Side {
    bid: Fixed,
    ask: Fixed,
    mid: Fixed,
}

#[derive(Debug, PartialEq, Serialize)]
struct CapacityView {
    yes: Fixed,
    no: Fixed,
}

/// Why a strike takes no order now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Untradable {
    /// From the cut-off nothing trades until settlement.
    PastCutoff,
    /// The underlying has no volatility level.
    NoLevel,
    /// The level is older than its staleness.
    StaleLevel,
    /// The underlying has no index it can deal at.
    NoIndex,
    /// The quote is out of what the maths prices, or its spread is past the expiry's largest.
    NoQuote,
    /// The strike or its underlying takes no new risk, by its own flag, every market's or a restriction: only a sale
    /// of what is held trades.
    ReduceOnly,
}

impl BinariesView {
    /// The binaries `engine` lists.
    fn of(engine: &Engine) -> Self {
        let params = engine.params().and_then(|params| params.binaries.as_ref());
        let mut listed: Listed = BTreeMap::new();
        for market in engine.markets().values() {
            if let Some(binary) = &market.spec.binary {
                listed
                    .entry(binary.underlying)
                    .or_default()
                    .entry((binary.expiry_ms, binary.kind))
                    .or_default()
                    .push((binary.strike, market.spec.id));
            }
        }
        for terms in params.iter().flat_map(|params| &params.underlyings) {
            listed.entry(terms.market).or_default();
        }
        let underlyings = listed
            .into_iter()
            .map(|(market, expiries)| {
                let terms = params.and_then(|params| params.underlying(market));
                let model = engine.binary_model(market);
                UnderlyingView {
                    market,
                    symbol: engine.markets().get(&market).map_or_else(String::new, |m| m.spec.symbol.clone()),
                    named: terms.is_some(),
                    volatility: model.and_then(|model| volatility(engine, model)),
                    vol_range: engine
                        .binary_vol_range(market)
                        .map(|(min_bps, max_bps)| VolRangeView { min_bps, max_bps }),
                    expiries: expiries
                        .into_iter()
                        .map(|((expiry_ms, kind), mut strikes)| {
                            strikes.sort();
                            expiry(engine, market, kind, expiry_ms, &strikes)
                        })
                        .collect(),
                }
            })
            .collect();
        BinariesView {
            now_ms: engine.now(),
            price_tick_bps: params.map(|params| params.price_tick_bps),
            min_set_interval_ms: MIN_SET_INTERVAL_MS,
            underlyings,
        }
    }
}

fn volatility(engine: &Engine, terms: &BinaryUnderlying) -> Option<VolatilityView> {
    let level = engine.binary_vol(terms.market)?;
    Some(VolatilityView {
        level_bps: level.level_bps,
        set_at_ms: level.set_at_ms,
        staleness_ms: terms.staleness_ms,
        shortest_staleness_ms: engine
            .binary_models()
            .filter(|model| model.underlying.market == terms.market)
            .map(|model| model.underlying.staleness_ms)
            .fold(terms.staleness_ms, Millis::min),
        prices: level.fresh(terms, engine.now()),
        prices_until_ms: level.set_at_ms + terms.staleness_ms,
        floor_bps: terms.atm_vol_floor_bps,
        ceiling_bps: terms.atm_vol_ceiling_bps,
    })
}

fn expiry(
    engine: &Engine,
    underlying: MarketId,
    kind: ExpiryKind,
    expiry_ms: Millis,
    strikes: &[(Fixed, MarketId)],
) -> ExpiryView {
    let spec = |id| engine.markets()[&id].spec.binary.clone().expect("listed as a binary");
    let first = spec(strikes[0].1);
    ExpiryView {
        kind,
        expiry_ms,
        cutoff_ms: first.cutoff_ms(),
        settlement_window_start_ms: first.window_start_ms(),
        settlement_window_ms: first.terms.settlement_window_ms,
        strikes: strikes.iter().map(|(strike, id)| strike_view(engine, underlying, *id, *strike)).collect(),
    }
}

fn strike_view(engine: &Engine, underlying: MarketId, id: MarketId, strike: Fixed) -> StrikeView {
    let market = &engine.markets()[&id];
    let one = Fixed::from_int(1);
    let quote = engine.binary_quote(id).ok();
    let reason = untradable(engine, underlying, id, quote.is_some());
    StrikeView {
        market: id,
        symbol: market.spec.symbol.clone(),
        strike,
        yes: quote.map(|q| Side { bid: q.bid, ask: q.ask, mid: q.mid }),
        no: quote.map(|q| Side { bid: one - q.ask, ask: one - q.bid, mid: one - q.mid }),
        tradable: reason.is_none(),
        reason,
        capacity: reason
            .is_none()
            .then(|| engine.binary_capacity(id))
            .flatten()
            .map(|capacity| CapacityView { yes: capacity.yes, no: capacity.no }),
    }
}

/// Why `market` takes no order now, in the order the engine checks: the cut-off, the level, the index, the quote; then
/// that it takes no new risk, which leaves only sales. The level is read against the model the series was listed with,
/// as the engine quotes it.
fn untradable(engine: &Engine, underlying: MarketId, market: MarketId, quoted: bool) -> Option<Untradable> {
    let spec = engine.markets()[&market].spec.binary.as_ref()?;
    if engine.now() >= spec.cutoff_ms() {
        return Some(Untradable::PastCutoff);
    }
    match (engine.binary_vol(underlying), engine.binary_series_model(market)) {
        (None, _) | (_, None) => return Some(Untradable::NoLevel),
        (Some(level), Some(model)) if !level.fresh(model, engine.now()) => return Some(Untradable::StaleLevel),
        _ => {}
    }
    if !quoted {
        let indexed = engine.markets().get(&underlying).is_some_and(|m| m.index(engine.now()).is_ok());
        return Some(if indexed { Untradable::NoQuote } else { Untradable::NoIndex });
    }
    let reduce_only =
        engine.is_reduce_only(&engine.markets()[&market]) || engine.is_reduce_only(&engine.markets()[&underlying]);
    reduce_only.then_some(Untradable::ReduceOnly)
}

/// An account's holding in one strike, as its holder reads it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct HoldingView {
    symbol: String,
    strike: Fixed,
    expiry_ms: Millis,
    side: HeldSide,
    contracts: Fixed,
    /// What the holder paid for each contract: the yes price, or one less it for a no holding.
    paid_per_contract: Fixed,
    /// What selling the holding back pays now, absent while the strike has no quote.
    #[serde(skip_serializing_if = "Option::is_none")]
    sell_back: Option<Fixed>,
    /// What the holding pays if it wins, one USD a contract.
    payout_if_wins: Fixed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum HeldSide {
    Yes,
    No,
}

/// `account`'s holdings in binary markets by market, the engine's sign (yes positive, no negative) shown as the
/// side the holder bought.
pub(crate) fn holdings(engine: &Engine, account: AccountId) -> BTreeMap<MarketId, HoldingView> {
    engine
        .binary_standings(account)
        .into_iter()
        .filter_map(|standing| {
            let spec = engine.markets().get(&standing.market)?;
            let binary = spec.spec.binary.as_ref()?;
            let view = HoldingView {
                symbol: spec.spec.symbol.clone(),
                strike: binary.strike,
                expiry_ms: binary.expiry_ms,
                side: if standing.qty.is_positive() { HeldSide::Yes } else { HeldSide::No },
                contracts: standing.qty.abs(),
                paid_per_contract: standing.paid_per_contract,
                sell_back: standing.sell_back,
                payout_if_wins: standing.payout,
            };
            Some((standing.market, view))
        })
        .collect()
}

/// The ladders of binary options with their prices and what they take.
/// Error cases:
/// - the sequencer has stopped
pub(super) async fn binaries(State(s): State<ApiState>) -> ApiResult<BinariesView> {
    Ok(Json(s.read(BinariesView::of).await?))
}
