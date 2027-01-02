//! The trigger index: each market's resting orders by the index mid at which a price first reaches
//! them. A stop is keyed at its price. From `V74` a limit is keyed where a fill paying its market's
//! least fill rate (`Engine::least_fill_rate`) first reaches it, so no price it could fill at leaves it
//! out, and each market's limits are re-keyed when that rate moves. From `V112` each book also holds the market
//! orders waiting for the market's reopening, which no price triggers.
//!
//! A micro-step takes a price's triggered orders one a unit, in order id order. This module calls that pass over the
//! orders a walk. Collecting and sorting the triggered orders at every unit would make a walk quadratic in their
//! number.
//!
//! The index therefore stores a copy of a walk's triggered orders by order id, in a `Walked`. A search builds the copy
//! when none exists for its market and mid. Building it sorts the triggered orders by id, so it takes O(n log n) time
//! in their number. While the engine stores its derived indexes between units, each later search finds the next order
//! in the stored copy, in time logarithmic in that number. A witness step's engine rebuilds its derived indexes before
//! each unit, so it builds the copy again from the orders it holds.
//!
//! The copy always equals what `HotIndexes::triggered` gives at its mid, because every change to the market's limits
//! and stops updates the copy:
//!
//! - a limit or stop order that leaves the book leaves the copy;
//! - a limit or stop order that enters the book drops the copy;
//! - a re-keying of the book drops the copy. A split changes or removes orders without updating the book, then
//!   re-keys the book.
//!
//! Waiting market orders never enter the copy, so they do not change it. A walk also drops the copy when it ends.

use std::collections::BTreeMap;
use std::ops::Bound;

use crate::Fixed;
use crate::account::RestingOrder;
use crate::command::OrderKind;
use crate::engine::Engine;
use crate::hot_indexes::HotIndexes;
use crate::protocol::ProtocolVersion;
use crate::spread_tier::SpreadTier;
use crate::types::{AccountId, MarketId, OrderId, Side};

/// Tenths of a bp in 100%.
const WHOLE_TENTH_BPS: i128 = 100_000;

#[derive(Debug, Default)]
pub(super) struct Triggers {
    /// Orders a mid at or above their key reaches: sell limits and buy stops.
    below: BTreeMap<(Fixed, OrderId), AccountId>,
    /// Orders a mid at or below their key reaches: buy limits and sell stops.
    above: BTreeMap<(Fixed, OrderId), AccountId>,
    /// Each indexed order's key and whether it is in `below`, so removing an order reads the key it
    /// was indexed at.
    keys: BTreeMap<OrderId, (Fixed, bool)>,
    /// The least fill rate, in tenths of a bp, the limits are keyed at.
    rate: i64,
    /// From `V112`, the market orders waiting for the market's reopening, which no price triggers.
    waiting: BTreeMap<OrderId, AccountId>,
    /// How many orders each account rests in the market, so a walk finds the next owner without scanning the book.
    owners: BTreeMap<AccountId, u32>,
}

/// The orders that a price at `mid` triggers in `market`, by order id, for a walk that takes them one a unit
/// (`HotIndexes::next_triggered`).
#[derive(Debug)]
pub(super) struct Walked {
    market: MarketId,
    mid: Fixed,
    orders: BTreeMap<OrderId, AccountId>,
}

impl Triggers {
    /// Counts an order `account` rests in the book in, or one it no longer rests out.
    fn own(&mut self, account: AccountId, rests: bool) {
        let count = self.owners.entry(account).or_default();
        if rests {
            *count += 1;
        } else {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.owners.remove(&account);
            }
        }
    }
}

impl HotIndexes {
    /// The triggered subset in the same time priority as the authoritative resting book.
    pub(crate) fn triggered(&self, market: MarketId, mid: Fixed) -> Vec<(OrderId, AccountId)> {
        self.refuse_orders_left_out();
        let Some(book) = self.triggers.get(&market) else { return Vec::new() };
        let mut orders: Vec<_> = book
            .below
            .range(..=(mid, OrderId::MAX))
            .chain(book.above.range((mid, 0)..))
            .map(|((_, id), account)| (*id, *account))
            .collect();
        orders.sort_unstable_by_key(|(id, _)| *id);
        orders
    }

    /// Returns the first order with an id after `after` that a mid of `mid` triggers in `market`. When `after` is
    /// `None`, returns the first triggered order. The result is the first order that `triggered` gives past `after`.
    /// When no copy of the triggered orders exists for this market and mid, the search first copies them into a
    /// `Walked`, which sorts them in O(n log n) time. Otherwise it searches the stored copy, in time logarithmic in
    /// their number.
    pub(crate) fn next_triggered(
        &mut self,
        market: MarketId,
        mid: Fixed,
        after: Option<OrderId>,
    ) -> Option<(OrderId, AccountId)> {
        if !self.walked.as_ref().is_some_and(|walked| walked.market == market && walked.mid == mid) {
            let orders = self.triggered(market, mid).into_iter().collect();
            self.walked = Some(Walked { market, mid, orders });
        }
        let orders = &self.walked.as_ref().expect("copied above").orders;
        let from = after.map_or(Bound::Unbounded, Bound::Excluded);
        orders.range((from, Bound::Unbounded)).next().map(|(order_id, account)| (*order_id, *account))
    }

    /// Drops the copy of the triggered orders that `next_triggered` stores. A walk calls it when it ends.
    pub(crate) fn end_walk(&mut self) {
        self.walked = None;
    }

    /// Returns the orders in the copy that `next_triggered` stores, in order id order, so that the close-out oracle
    /// can check them against a full scan. Returns an empty list when there is no copy.
    #[cfg(feature = "closeout-oracle")]
    pub(crate) fn walked_orders(&self) -> Vec<(OrderId, AccountId)> {
        let walked = self.walked.iter().flat_map(|walked| walked.orders.iter());
        walked.map(|(order_id, account)| (*order_id, *account)).collect()
    }

    /// Returns the first market order waiting in `market` for its reopening whose id is after `after`, or the first
    /// one when `after` is `None`.
    pub(crate) fn next_waiting(&self, market: MarketId, after: Option<OrderId>) -> Option<(OrderId, AccountId)> {
        let from = after.map_or(Bound::Unbounded, Bound::Excluded);
        let waiting = &self.triggers.get(&market)?.waiting;
        waiting.range((from, Bound::Unbounded)).next().map(|(order_id, account)| (*order_id, *account))
    }

    /// The first account after `after`, or the first, that rests an order in `market`.
    pub(crate) fn next_resting_owner(&self, market: MarketId, after: Option<AccountId>) -> Option<AccountId> {
        self.refuse_orders_left_out();
        let owners = &self.triggers.get(&market)?.owners;
        let from = after.map_or(Bound::Unbounded, Bound::Excluded);
        owners.range((from, Bound::Unbounded)).next().map(|(account, _)| *account)
    }

    /// The market orders waiting in `market` for its reopening, in order id order.
    pub(crate) fn waiting(&self, market: MarketId) -> Vec<(OrderId, AccountId)> {
        self.refuse_orders_left_out();
        let Some(book) = self.triggers.get(&market) else { return Vec::new() };
        book.waiting.iter().map(|(id, account)| (*id, *account)).collect()
    }

    /// Ends the step if a micro-step's witness left out an account's orders: a book then holds only some of the
    /// orders the accounts given rest, and the honest lists name the account of each order a walk reaches only for the
    /// books of accounts given whole. A witness builder's trial records each such read.
    fn refuse_orders_left_out(&self) {
        if self.orders_left_out {
            crate::tracked::missing(crate::tracked::Missing::Orders);
        }
        if let Some(probe) = &self.probe {
            probe.record(None, crate::account::EntryKind::Order, None);
        }
    }

    /// Each market's trigger book that holds an order, as text: a market no order ever rested in may or
    /// may not have an empty book.
    pub(super) fn keyed_triggers(&self) -> Vec<(MarketId, String)> {
        let occupied = self.triggers.iter().filter(|(_, book)| !book.keys.is_empty() || !book.waiting.is_empty());
        occupied.map(|(market, book)| (*market, format!("{book:?}"))).collect()
    }

    /// Re-keys `market`'s limits at `rate` from `orders`, its whole resting book, unless they are keyed
    /// at it already.
    pub(super) fn key_triggers<'a>(
        &mut self,
        market: MarketId,
        rate: i64,
        orders: impl Iterator<Item = (AccountId, &'a RestingOrder)>,
    ) {
        if self.triggers.entry(market).or_default().rate == rate {
            return;
        }
        self.rekey(market, rate, orders);
    }

    /// Rebuilds `market`'s trigger book at `rate` from `orders`, its whole resting book, keyed or not.
    pub(super) fn rekey<'a>(
        &mut self,
        market: MarketId,
        rate: i64,
        orders: impl Iterator<Item = (AccountId, &'a RestingOrder)>,
    ) {
        // A split changes or removes a book's orders directly and then re-keys the book, so the copy of the old book is
        // dropped.
        self.drop_walked(market);
        self.triggers.insert(market, Triggers { rate, ..Triggers::default() });
        orders.for_each(|(account, order)| self.order(account, order, true));
    }

    /// Adds an order at its key, or removes it from the key it was added at: a sell limit and a buy
    /// stop trigger once the mid is at or above the key, a buy limit and a sell stop once it is at or
    /// below it.
    pub(super) fn order(&mut self, account: AccountId, order: &RestingOrder, insert: bool) {
        if matches!(order.kind, OrderKind::Market { .. }) {
            let book = self.triggers.entry(order.market).or_default();
            if insert {
                if book.waiting.insert(order.order_id, account).is_none() {
                    book.own(account, true);
                }
            } else if book.waiting.remove(&order.order_id).is_some() {
                book.own(account, false);
            }
            return;
        }
        if !insert {
            let Some(book) = self.triggers.get_mut(&order.market) else { return };
            if let Some((key, below)) = book.keys.remove(&order.order_id) {
                let index = if below { &mut book.below } else { &mut book.above };
                index.remove(&(key, order.order_id));
                book.own(account, false);
                if let Some(walked) = self.walked.as_mut().filter(|walked| walked.market == order.market) {
                    walked.orders.remove(&order.order_id);
                }
            }
            return;
        }
        // An order entering the book may be one that the copy's mid triggers. Dropping the copy makes the next search
        // copy the book again.
        self.drop_walked(order.market);
        let book = self.triggers.entry(order.market).or_default();
        let (key, below) = match (order.kind, order.side) {
            (OrderKind::Limit { price }, side) => (reach(price, side, book.rate), side == Side::Sell),
            (OrderKind::Stop { price }, side) => (price, side == Side::Buy),
            (OrderKind::Market { .. }, _) => unreachable!("a waiting market order is indexed above"),
        };
        let index = if below { &mut book.below } else { &mut book.above };
        index.insert((key, order.order_id), account);
        if book.keys.insert(order.order_id, (key, below)).is_none() {
            book.own(account, true);
        }
    }

    /// Drops the copy of the triggered orders that `next_triggered` stores, if the copy is of `market`.
    fn drop_walked(&mut self, market: MarketId) {
        if self.walked.as_ref().is_some_and(|walked| walked.market == market) {
            self.walked = None;
        }
    }
}

impl Engine {
    /// Updates a trigger at the same boundary as the authoritative resting order, keying a new one's
    /// market at the least fill rate in force first.
    pub(crate) fn index_order(&mut self, account: AccountId, order: &RestingOrder, insert: bool) {
        if insert {
            self.key_triggers(order.market);
        }
        if let Some(indexes) = self.hot_indexes.as_mut() {
            indexes.order(account, order, insert);
        }
    }

    /// Re-keys `market`'s resting limits when the least fill rate in force is not the one they are
    /// keyed at: its bands or its close-spread ceiling moved, or the protocol version did.
    pub(crate) fn key_triggers(&mut self, market: MarketId) {
        self.key_market_triggers(market, false);
    }

    /// Rebuilds `market`'s trigger book from its resting orders, as after a split moved their prices.
    pub(crate) fn rekey_triggers(&mut self, market: MarketId) {
        self.key_market_triggers(market, true);
    }

    /// Keys `market`'s resting limits at the least fill rate in force, rebuilding its book from its resting orders when
    /// `always` or when the rate moved.
    fn key_market_triggers(&mut self, market: MarketId, always: bool) {
        self.untracked(|engine| engine.key_market_triggers_upkeep(market, always));
    }

    /// `key_market_triggers`'s work, which runs untracked.
    fn key_market_triggers_upkeep(&mut self, market: MarketId, always: bool) {
        let rate = self.least_fill_rate(market);
        let Some(indexes) = self.hot_indexes.as_mut() else { return };
        let accounts = &self.accounts;
        let orders = self.markets[&market].resting.iter().map(|(order_id, account)| {
            // The resting book and the accounts' orders change together (`Engine::remove_order`).
            (*account, accounts[account].orders.get(order_id).expect("a resting book entry is its account's order"))
        });
        if always {
            indexes.rekey(market, rate, orders);
        } else {
            indexes.key_triggers(market, rate, orders);
        }
    }

    /// The least share of the index mid any fill in `market` pays from `V74`, in tenths of a bp: the
    /// lower of its least spread band and its close-spread ceiling. The stress and toxicity charges
    /// are never negative, from `V52` every fill pays its bands at a size multiplier of at least 1x,
    /// and only a pure close is clamped, to the ceiling (`Engine::bounded_close_charge`). Zero before
    /// `V74`, which keys each limit at its price.
    pub(crate) fn least_fill_rate(&self, market: MarketId) -> i64 {
        if self.protocol_version < ProtocolVersion::V74 {
            return 0;
        }
        let least = self.markets[&market].spec.spread_tiers().iter().map(SpreadTier::tenth_bps).min().unwrap_or(0);
        self.close_spread_ceiling(market).map_or(least, |bps| least.min(bps.saturating_mul(10)))
    }
}

/// The index mid at which a limit at `price` first comes within reach of a fill paying at least `rate`
/// tenths of a bp of the mid, floored to the raw unit: a buy's highest mid `m` with
/// `m + floor(m x rate) <= price`, and a sell's lowest with `m - floor(m x rate) >= price`, a rate of
/// 100% or more taken as just under it. A rate of zero keys the limit at its price, as does a product
/// past the `i128` range, which only widens what a price visits.
pub(crate) fn reach(price: Fixed, side: Side, rate: i64) -> Fixed {
    let (limit, rate) = (price.raw(), i128::from(rate).clamp(0, WHOLE_TENTH_BPS - 1));
    let key = match side {
        Side::Buy => limit
            .checked_add(1)
            .and_then(|above| above.checked_mul(WHOLE_TENTH_BPS))
            .map(|scaled| (scaled - 1) / (WHOLE_TENTH_BPS + rate)),
        Side::Sell => (limit - 1).checked_mul(WHOLE_TENTH_BPS).map(|scaled| scaled / (WHOLE_TENTH_BPS - rate) + 1),
    };
    key.map_or(price, Fixed::from_raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a fill at `mid` costs at least, in raw units, at `rate` tenths of a bp.
    fn least_spread(mid: i128, rate: i128) -> i128 {
        mid * rate / WHOLE_TENTH_BPS
    }

    #[test]
    fn a_limit_is_keyed_at_the_last_mid_a_fill_paying_the_rate_could_reach() {
        for limit in (1..=3_000).chain([999_999_999_937, 100_000 * 1_000_000_000 + 7, Fixed::MAX_INPUT.raw()]) {
            for rate in [0, 1, 7, 10, 99, 500, 1_234, 50_000, 99_999] {
                let price = Fixed::from_raw(limit);
                // A buy fills only where the mid plus the least spread is at or under the limit.
                let buy = reach(price, Side::Buy, rate).raw();
                assert!(buy + least_spread(buy, rate.into()) <= limit, "buy {limit} at {rate}: key {buy}");
                assert!(buy + 1 + least_spread(buy + 1, rate.into()) > limit, "buy {limit} at {rate}: key {buy}");
                // A sell fills only where the mid less the least spread is at or over the limit.
                let sell = reach(price, Side::Sell, rate).raw();
                assert!(sell - least_spread(sell, rate.into()) >= limit, "sell {limit} at {rate}: key {sell}");
                assert!(sell - 1 - least_spread(sell - 1, rate.into()) < limit, "sell {limit} at {rate}: key {sell}");
            }
        }
    }

    #[test]
    fn a_zero_rate_or_an_overflowing_product_keys_a_limit_at_its_price() {
        for price in [Fixed::from_raw(1), Fixed::from_int(100_000), Fixed::from_raw(i128::MAX / 10)] {
            for side in [Side::Buy, Side::Sell] {
                assert_eq!(reach(price, side, 0), price);
            }
        }
        let huge = Fixed::from_raw(i128::MAX / 10);
        assert_eq!(reach(huge, Side::Buy, 10), huge);
        assert_eq!(reach(huge, Side::Sell, 10), huge);
        // A rate of 100% or more is taken as just under it, so a sell still has a key.
        let price = Fixed::from_int(100);
        assert_eq!(reach(price, Side::Sell, 100_000), reach(price, Side::Sell, 99_999));
        assert_eq!(reach(price, Side::Buy, 250_000), reach(price, Side::Buy, 99_999));
    }

    #[test]
    fn an_order_leaves_from_the_key_it_was_indexed_at() {
        let order = |order_id, side| RestingOrder {
            order_id,
            client_id: 0,
            market: 1,
            side,
            qty: Fixed::from_int(1),
            kind: OrderKind::Limit { price: Fixed::from_int(100) },
            reduce_only: false,
            take_profit: None,
            stop_loss: None,
            trail_bps: None,
            link: None,
        };
        let (buy, sell) = (order(1, Side::Buy), order(2, Side::Sell));
        let mut indexes = HotIndexes::default();
        indexes.key_triggers(1, 1_000, std::iter::empty());
        indexes.order(AccountId([1; 20]), &buy, true);
        indexes.order(AccountId([1; 20]), &sell, true);
        // At 1% the buy is reached from 99.0099..., the sell from 101.0101...
        assert_eq!(indexes.triggered(1, Fixed::from_int(99)), [(1, AccountId([1; 20]))]);
        assert_eq!(indexes.triggered(1, Fixed::from_int(102)), [(2, AccountId([1; 20]))]);
        assert!(indexes.triggered(1, Fixed::from_int(100)).is_empty());
        // A rate moved in place does not move where an indexed order leaves from.
        indexes.triggers.get_mut(&1).expect("keyed").rate = 0;
        indexes.order(AccountId([1; 20]), &buy, false);
        indexes.order(AccountId([1; 20]), &sell, false);
        let book = &indexes.triggers[&1];
        assert!(book.below.is_empty() && book.above.is_empty() && book.keys.is_empty());
    }

    /// A walk that takes the triggered orders one a unit through `next_triggered` takes, at every unit, the first order
    /// that `triggered` gives past the last one it took. Between searches, the test makes these changes:
    ///
    /// - orders enter and leave either of two books;
    /// - a book is re-keyed, sometimes after every order of its market is cancelled directly, in the same way as a
    ///   split that rounds every order to nothing;
    /// - a walk ends, and the test starts the next walk on a randomly chosen market at a newly drawn mid.
    #[test]
    fn a_walk_takes_the_first_triggered_order_past_the_last_while_the_books_change() {
        let mut state = 0x2327_u64;
        let mut draw = move |n: u64| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) % n
        };
        let mut indexes = HotIndexes::default();
        let mut resting: BTreeMap<OrderId, (AccountId, RestingOrder)> = BTreeMap::new();
        for market in [1, 2] {
            indexes.key_triggers(market, 1_000, std::iter::empty());
        }
        let (mut walk, mut mid, mut after) = (1, Fixed::from_int(100), None);
        let (mut taken, mut left_mid_walk) = (0, 0);
        for order_id in 1..4_000 {
            match draw(10) {
                0..=3 => {
                    let price = Fixed::from_int(95 + draw(11) as i64);
                    let kind = if draw(2) == 0 { OrderKind::Limit { price } } else { OrderKind::Stop { price } };
                    let side = if draw(2) == 0 { Side::Buy } else { Side::Sell };
                    let order = RestingOrder {
                        order_id,
                        client_id: 0,
                        market: 1 + draw(2) as MarketId,
                        side,
                        qty: Fixed::from_int(1),
                        kind,
                        reduce_only: false,
                        take_profit: None,
                        stop_loss: None,
                        trail_bps: None,
                        link: None,
                    };
                    let account = AccountId([draw(5) as u8; 20]);
                    indexes.order(account, &order, true);
                    resting.insert(order_id, (account, order));
                }
                4 | 5 if !resting.is_empty() => {
                    let leaving = *resting
                        .keys()
                        .nth(draw(resting.len() as u64) as usize)
                        .expect("the drawn place is below the number of resting orders");
                    let (account, order) = resting.remove(&leaving).expect("resting");
                    indexes.order(account, &order, false);
                    left_mid_walk += usize::from(after.is_some() && order.market == walk);
                }
                6 => {
                    let market = 1 + draw(2) as MarketId;
                    // A split may cancel every order of the market directly, then re-key the empty book.
                    if draw(4) == 0 {
                        resting.retain(|_, (_, order)| order.market != market);
                    }
                    let orders = resting.values().filter(|(_, order)| order.market == market);
                    indexes.rekey(market, [0, 500, 1_000][draw(3) as usize], orders.map(|(a, o)| (*a, o)));
                }
                _ => {
                    let first_past =
                        indexes.triggered(walk, mid).into_iter().find(|(id, _)| after.is_none_or(|a| *id > a));
                    let next = indexes.next_triggered(walk, mid, after);
                    assert_eq!(next, first_past, "market {walk} at {mid:?} after {after:?}");
                    after = next.map(|(id, _)| id);
                    taken += usize::from(next.is_some());
                    if next.is_none() {
                        indexes.end_walk();
                        (walk, mid) = (1 + draw(2) as MarketId, Fixed::from_int(97 + draw(7) as i64));
                    }
                }
            }
        }
        assert!(taken > 500 && left_mid_walk > 50, "the walks took {taken} orders, {left_mid_walk} left mid-walk");
    }
}
