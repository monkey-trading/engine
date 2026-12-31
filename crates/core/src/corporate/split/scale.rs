//! What a split scales: the market's prices, each account's position, cash in lieu and resting orders, and each
//! position's levels. Each scaled price rounds once: an entry against its holder, a resting limit or stop price so it
//! never executes sooner, and market prices toward zero. Quantities round toward zero; the fraction rounded off a
//! position is closed at the post-split mark, and a resting order left with no quantity or price, above the input
//! bound, or with an unrepresentable price, is cancelled.

use std::collections::BTreeSet;

use crate::Fixed;
use crate::account::Position;
use crate::command::OrderKind;
use crate::corporate::cash::{usd_down, valuation_fx};
use crate::engine::{Engine, MarketState};
use crate::fixed::Rounding;
use crate::levels::{PositionLevels, Trail, TrailPeaks};
use crate::market::QuoteCurrency;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId, Millis, OrderId, Side};

/// Why a split fails when a scaled position quantity leaves the input bound.
const BOUND: &str = "split quantity exceeds the input bound";
/// Why a split fails when a scaled value leaves the representable range.
pub(super) const OVERFLOW: &str = "split quantity or price overflows";

/// A resting order's scaled kind and quantity, and from `V79` its scaled levels when it names any.
pub(super) type ScaledOrder = (OrderKind, Fixed, Option<PositionLevels>);

/// What a split of `old` units into `new` reads of its market to scale an account's books: the post-split mark, the
/// FX valuation the cash in lieu converts at, and the market's currency.
pub(super) struct SplitTerms {
    pub(super) market: MarketId,
    pub(super) new: u32,
    pub(super) old: u32,
    mark: Option<Fixed>,
    fx: Result<Option<Fixed>, String>,
    currency: QuoteCurrency,
}

/// One account's changes from a split but its position's levels, computed before any is applied.
#[derive(Clone, Debug)]
pub(super) struct ScaledBooks {
    /// The position before the split and its scaled books, with no quantity when it was rounded away; unset when
    /// the account held none.
    pub(super) position: Option<(Position, Position)>,
    /// The balance after the cash in lieu, when one was settled.
    pub(super) balance: Option<Fixed>,
    /// Signed USD realised on the fraction rounded off the position, when one was rounded off.
    pub(super) in_lieu: Option<Fixed>,
    /// Each resting order in the market, with its scaled kind, quantity and from `V79` levels, or `None` to cancel
    /// it.
    pub(super) orders: Vec<(OrderId, Option<ScaledOrder>)>,
    /// From `V99`, the orders in `orders` cancelled only because the other leg of their pair was.
    pub(super) linked: BTreeSet<OrderId>,
}

impl SplitTerms {
    /// The terms of splitting `market`, `state` as it stands before the split: its mark scaled as the split scales it.
    /// Error cases:
    /// - the mark rounds to zero or overflows
    pub(super) fn before(market: MarketId, state: &MarketState, new: u32, old: u32) -> Result<Self, String> {
        let mark = state.mark.map(|mark| positive_price(mark, old, new, Rounding::TowardZero)).transpose()?;
        Ok(Self { market, new, old, mark, fx: valuation_fx(state), currency: state.spec.quote_currency() })
    }

    /// The terms of splitting `market`, `state` as the split has scaled it.
    pub(super) fn after(market: MarketId, state: &MarketState, new: u32, old: u32) -> Self {
        Self { market, new, old, mark: state.mark, fx: valuation_fx(state), currency: state.spec.quote_currency() }
    }
}

impl Engine {
    /// `account`'s books in the split market scaled by `terms`, all but its position's levels: its position's
    /// quantity rounded toward zero, the fraction rounded off closed at the post-split mark as cash in lieu, its entry
    /// against it, and each resting order's price so it never executes sooner, an order a client chose that leaves
    /// the input bound, rounds to zero or overflows cancelled with, from `V99`, the other leg of its pair.
    /// Error cases:
    /// - the account is missing, a scaled entry rounds to zero, or a scaled value overflows
    /// - a position quantity would exceed the input bound
    /// - a rounded-off fraction has no post-split mark or usable FX valuation to settle at
    pub(super) fn scale_books(&self, account: AccountId, terms: &SplitTerms) -> Result<ScaledBooks, String> {
        let (market, new, old) = (terms.market, terms.new, terms.old);
        let state = self.accounts.get(&account).ok_or("a split's account is missing")?;
        let (mut position, mut balance, mut in_lieu) = (None, None, None);
        if let Some(held) = state.positions.get(&market).copied() {
            let (qty, remainder) = scale_quantity(held.qty, new, old)?;
            if qty.abs() > Fixed::MAX_INPUT {
                return Err(BOUND.into());
            }
            let against_holder = if held.qty.is_positive() { Rounding::Up } else { Rounding::Down };
            let entry = positive_price(held.entry, old, new, against_holder)?;
            if remainder != 0 {
                let mark = terms.mark.ok_or("cash in lieu needs a post-split mark")?;
                // Closing `remainder / old` raw units at the mark realises its PnL, rounded down.
                let pnl = (mark - entry)
                    .checked_mul_div(Fixed::from_raw(remainder), Fixed::from_int(old.into()), Rounding::Down)
                    .ok_or(OVERFLOW)?;
                let amount = usd_down(terms.currency, pnl, terms.fx.clone()?)?;
                balance = Some(Fixed::from_raw(state.balance.raw().checked_add(amount.raw()).ok_or(OVERFLOW)?));
                in_lieu = Some(amount);
            }
            position = Some((held, Position { qty, entry }));
        }
        let mut orders = Vec::new();
        for order in state.orders.values().filter(|o| o.market == market) {
            // A client chooses its order's size and price, so an order that leaves the input
            // bound, rounds to zero or overflows is cancelled rather than failing the split.
            let (limit, stop) = match order.side {
                Side::Buy => (Rounding::Down, Rounding::Up),
                Side::Sell => (Rounding::Up, Rounding::Down),
            };
            let scaled = match order.kind {
                OrderKind::Limit { price } => {
                    scale(price, old, new, limit).ok().map(|price| (OrderKind::Limit { price }, price))
                }
                OrderKind::Stop { price } => {
                    scale(price, old, new, stop).ok().map(|price| (OrderKind::Stop { price }, price))
                }
                // From `V112` a market order waiting for its market's reopening rests: its quote scales as a
                // limit's price does, so its slippage bound reads the same distance in the new units.
                OrderKind::Market { quoted, max_slippage_bps } => scale(quoted, old, new, limit)
                    .ok()
                    .map(|quoted| (OrderKind::Market { quoted, max_slippage_bps }, quoted)),
            };
            // A resting quantity was within the input bound, so its product with a `u32` fits.
            let qty = scale_quantity(order.qty, new, old)?.0;
            // From `V79` an entry order's levels scale as its position's would.
            let named = PositionLevels::named(order.take_profit, order.stop_loss, order.trail_bps);
            let levels = named.map(|levels| scale_levels(levels, order.side, old, new, false));
            match (scaled, levels) {
                (Some((kind, price)), None | Some(Some(_)))
                    if price.is_positive() && !qty.is_zero() && qty <= Fixed::MAX_INPUT =>
                {
                    orders.push((order.order_id, Some((kind, qty, levels.flatten()))));
                }
                _ => orders.push((order.order_id, None)),
            }
        }
        // From `V99` a pair stands or falls together: a leg cancelled takes its partner with it.
        let leaving: BTreeSet<_> = orders.iter().filter(|(_, change)| change.is_none()).map(|(id, _)| *id).collect();
        let mut linked = BTreeSet::new();
        for (order_id, change) in &mut orders {
            if change.is_some() && state.orders[order_id].link.is_some_and(|partner| leaving.contains(&partner)) {
                *change = None;
                linked.insert(*order_id);
            }
        }
        Ok(ScaledBooks { position, balance, in_lieu, orders, linked })
    }

    /// The levels of `account`'s position `held` in the split market after the split, with `peaks` the market's
    /// scaled record prices and `lost` the entries the scaling lost: the scaled levels, or `None` when the split
    /// takes them off, unset when it holds none; the levels it takes off; and whether their trailing stop lost its
    /// entry.
    /// From `V79` the levels scale as the position's resting orders' prices do, and go with a position rounded away
    /// or a level scaled out of range; from `V96` a trail goes with its lost entry, or when its stop off the scaled
    /// best is no valid price.
    pub(super) fn scale_position_levels(
        &self,
        account: AccountId,
        terms: &SplitTerms,
        (held, scaled): (Position, Position),
        peaks: &TrailPeaks,
        lost: &[(bool, u64)],
    ) -> (Option<Option<PositionLevels>>, Option<PositionLevels>, bool) {
        let levels = self.accounts.get(&account).and_then(|state| state.levels.get(&terms.market).copied());
        let Some(levels) = levels else { return (None, None, false) };
        let side = if held.qty.is_positive() { Side::Buy } else { Side::Sell };
        // A trail's entry was lost when the scaling lost an entry at or after the stop's attachment that no kept entry
        // precedes: the one that covered it. An earlier account's release can take a kept entry no stop then covers,
        // but never the one that covers this stop, so the entries before it stand.
        let trail_lost = |trail: Trail| {
            let kept = peaks.covering(trail.long, trail.since).map(|(seq, _)| seq);
            let lost_at = |(long, seq): &(bool, u64)| *long == trail.long && *seq >= trail.since;
            lost.iter().filter(|entry| lost_at(entry)).any(|(_, seq)| kept.is_none_or(|kept| *seq < kept))
        };
        let stop_lost = levels.trail.is_some_and(trail_lost);
        // A trail whose stop, off the scaled best, is no valid price could never fire.
        let unpriceable = levels.trail.is_some_and(|trail| {
            let best = peaks.best(trail.long, trail.since);
            !stop_lost && best.is_none_or(|best| !trail.stop(best).is_valid_input())
        });
        let keeps = !scaled.qty.is_zero() && !stop_lost && !unpriceable;
        let guarded = self.protocol_version >= ProtocolVersion::V103;
        let kept = keeps.then(|| scale_levels(levels, side, terms.old, terms.new, guarded)).flatten();
        (Some(kept), kept.is_none().then_some(levels), stop_lost)
    }
}

/// `state` with its prices scaled by a split of `old` units into `new` going ex at `ex_open`, each toward zero, and
/// the record-price entries the scaling lost: from `V96` the record prices trailing stops follow scale as their stops'
/// prices do, a long's down and a short's up, and an entry scaled out of range is lost with its stops, which the
/// split drops as it scales each account.
/// Error cases:
/// - a market price rounds to zero or overflows
pub(super) fn scaled_market(
    state: &MarketState,
    old: u32,
    new: u32,
    ex_open: Millis,
) -> Result<(MarketState, Vec<(bool, u64)>), String> {
    let market_price = |value| positive_price(value, old, new, Rounding::TowardZero);
    let mut market = state.clone();
    market.mark = market.mark.map(market_price).transpose()?;
    market.processed_index = market
        .processed_index
        .map(|mut index| {
            index.mid = market_price(index.mid)?;
            Ok::<_, String>(index)
        })
        .transpose()?;
    for quote in market.quotes.values_mut() {
        quote.mid = market_price(quote.mid)?;
    }
    market.stress.move_ref =
        market.stress.move_ref.map(|(at, value)| market_price(value).map(|value| (at, value))).transpose()?;
    for bucket in &mut market.stress.move_window {
        bucket.low = market_price(bucket.low)?;
        bucket.high = market_price(bucket.high)?;
    }
    market.last_split_at = Some(ex_open);
    let lost = market.trail_peaks.scaled(|long, price| {
        let rounding = if long { Rounding::Down } else { Rounding::Up };
        scale(price, old, new, rounding).ok().filter(|price| price.is_valid_input())
    });
    Ok((market, lost))
}

/// A markout's price, measured from its fill's index, scaled by a split of `old` units into `new`, toward zero.
/// Error cases:
/// - the price rounds to zero or overflows
pub(super) fn scaled_markout_price(price: Fixed, old: u32, new: u32) -> Result<Fixed, String> {
    positive_price(price, old, new, Rounding::TowardZero)
}

/// A position's levels on `side` (long for a buy) scaled by `new / old` as resting orders' prices are:
/// its take profit as a limit closing it, its stop loss as a stop, so neither fires sooner; `None` when
/// either rounds to zero or leaves the input bound.
fn scale_levels(levels: PositionLevels, side: Side, old: u32, new: u32, guarded: bool) -> Option<PositionLevels> {
    // The take profit closes a long as a sell limit, rounded up, and the stop loss as a sell stop,
    // rounded down; a short's the other way.
    let (take, stop) = match side {
        Side::Buy => (Rounding::Up, Rounding::Down),
        Side::Sell => (Rounding::Down, Rounding::Up),
    };
    let scaled = |level: Option<Fixed>, rounding| match level {
        None => Some(None),
        Some(level) => scale(level, old, new, rounding).ok().filter(|price| price.is_valid_input()).map(Some),
    };
    // From `V103` a take profit scaled out of range goes alone: a guaranteed stop is a promise its level keeps.
    let take_profit = match scaled(levels.take_profit, take) {
        Some(scaled) => scaled,
        None if guarded && levels.guaranteed => None,
        None => return None,
    };
    // A guaranteed stop's level is held to the nearest price the book keeps when scaling would take it past one.
    let stop_loss = match (levels.stop_loss, guarded && levels.guaranteed) {
        (Some(level), true) => Some(clamped(scale(level, old, new, stop), level, old, new)),
        (level, _) => scaled(level, stop)?,
    };
    Some(PositionLevels {
        take_profit,
        stop_loss,
        trail: levels.trail,
        guaranteed: levels.guaranteed,
        premium_tenth_bps: levels.premium_tenth_bps,
        sequence: levels.sequence,
    })
}

/// `scaled`, a level's scaling by `new / old`, or the nearest valid price when it is unrepresentable or leaves the
/// input bound: the smallest price when the split shrinks the level, the largest when it grows it.
fn clamped(scaled: Result<Fixed, String>, level: Fixed, old: u32, new: u32) -> Fixed {
    match scaled {
        Ok(price) if price.is_valid_input() => price,
        _ if new > old || level.is_zero() => Fixed::from_raw(1),
        _ => Fixed::MAX_INPUT,
    }
}

/// `value × numerator / denominator`, rounded once as `rounding` says.
/// Error cases:
/// - the result is unrepresentable
fn scale(value: Fixed, numerator: u32, denominator: u32, rounding: Rounding) -> Result<Fixed, String> {
    value
        .checked_mul_div(Fixed::from_raw(numerator.into()), Fixed::from_raw(denominator.into()), rounding)
        .ok_or_else(|| OVERFLOW.into())
}

/// A scaled market price or entry, which must stay positive to keep valuing the books.
/// Error cases:
/// - the result is unrepresentable or rounds to zero
fn positive_price(value: Fixed, numerator: u32, denominator: u32, rounding: Rounding) -> Result<Fixed, String> {
    let price = scale(value, numerator, denominator, rounding)?;
    if price.is_positive() { Ok(price) } else { Err("split price rounds to zero".into()) }
}

/// A quantity scaled by `new / old` toward zero, and the signed raw remainder of `qty × new` over
/// `old` that the rounding drops.
/// Error cases:
/// - the product overflows
fn scale_quantity(qty: Fixed, new: u32, old: u32) -> Result<(Fixed, i128), String> {
    let product = qty.raw().checked_mul(new.into()).ok_or(OVERFLOW)?;
    Ok((Fixed::from_raw(product / i128::from(old)), product % i128::from(old)))
}

#[cfg(test)]
mod scale_tests {
    use super::*;

    #[test]
    fn a_take_profit_scaled_out_of_range_goes_alone_from_a_guaranteed_stop_and_from_it_only() {
        let (take_profit, stop_loss) = (Fixed::from_int(600_000_000), Fixed::from_int(400_000_000));
        let ordinary =
            PositionLevels { take_profit: Some(take_profit), stop_loss: Some(stop_loss), ..Default::default() };
        let guaranteed = PositionLevels { guaranteed: true, ..ordinary };
        // Doubled, the take profit leaves the input bound and the stop loss stays inside it.
        let kept = scale_levels(guaranteed, Side::Buy, 2, 1, true).expect("the guarantee stays");
        assert_eq!(
            (kept.take_profit, kept.stop_loss, kept.guaranteed),
            (None, Some(Fixed::from_int(800_000_000)), true)
        );
        // A stop scaled out of range is held to the nearest price instead, so the guarantee outlives the split.
        let stop_out =
            PositionLevels { stop_loss: Some(Fixed::from_int(600_000_000)), take_profit: None, ..guaranteed };
        assert_eq!(scale_levels(stop_out, Side::Buy, 2, 1, true).unwrap().stop_loss, Some(Fixed::MAX_INPUT));
        let tiny = PositionLevels { stop_loss: Some(Fixed::from_raw(1)), take_profit: None, ..guaranteed };
        assert_eq!(scale_levels(tiny, Side::Buy, 1, 2, true).unwrap().stop_loss, Some(Fixed::from_raw(1)));
        // Before the version, and for an ordinary stop, both levels go.
        assert_eq!(scale_levels(guaranteed, Side::Buy, 2, 1, false), None);
        assert_eq!(scale_levels(ordinary, Side::Buy, 2, 1, true), None);
    }
}
