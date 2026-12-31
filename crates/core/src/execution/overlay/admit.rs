//! Whether a decoded continuation's multi-order overlay is one the legs' units leave, never a panic. Its parts are
//! the state's but for what the priced legs' fills move: the account's positions, open times and levels in the legs'
//! markets, before `V117` bets a debt sells back, cash between the account and the house, the order counter, the
//! markets' aggregates as the account's positions move them, their stress within the stress table, a released trailing
//! stop's record prices, and the account's period result, volume book and, before `V117`, write-off record within the
//! notional bound and the relations their operations rely on; from `V117` a leg settles no debt, so the bets, the
//! write-offs and the write-off record stay the state's. Each markout it matched is the queued one with what a match takes, and each it
//! queued is a priced leg's.

use std::collections::BTreeMap;

use crate::Fixed;
use crate::account::{Account, Position};
use crate::command::MultiLeg;
use crate::deposits::ReversedDeposits;
use crate::emissions::PeriodResult;
use crate::engine::{Engine, Markout};
use crate::execution::MultiOrderWalk;
use crate::execution::risk::LegFill;
use crate::execution::undo::{MarketPart, Parts};
use crate::fixed::Rounding;
use crate::machine::work::in_bound;
use crate::protocol::ProtocolVersion;
use crate::stress::{MAX_MOVE_BUCKETS, StressState};
use crate::toxicity::HORIZON_MS;
use crate::types::{AccountId, MarketId, Millis};
use crate::volume_tier::{AccountVolume, MAX_CLOSING_LOTS, MAX_OPENING_LOTS, MIN_HOLD_MS, WINDOW_DAYS, day_of};

impl Engine {
    /// Whether the state holds what `walk`'s overlay keeps as the legs' units leave it (module docs).
    pub(crate) fn admits_overlay(&self, walk: &MultiOrderWalk) -> bool {
        let overlay = &walk.overlay;
        let parts_fit = overlay.parts.as_ref().is_none_or(|parts| self.admits_parts(parts, walk));
        let markets: Vec<MarketId> = walk.req.legs.iter().map(|leg| leg.market).collect();
        // Each row is of the order's account. The check reads that account's whole list of pending markouts
        // (`Engine::holds_markout`), so the witness gives all of them. Checking the rows therefore adds nothing to what
        // bounds a unit's reads.
        let account = walk.req.account;
        let matched_fit = self.accounts.contains_key(&account)
            && self.unrecorded(|| {
                overlay.matched.iter().all(|(at, row)| self.admits_matched(*at, row, account, &markets))
            });
        // An order is accepted once every leg is priced and booked.
        let settled = walk.booking.is_none() && walk.priced.len() == walk.req.legs.len();
        if walk.accepted && !settled {
            return false;
        }
        // Before the order is accepted each finished leg queued one markout; once it is, the earliest go first.
        let Some(finished) = walk.priced.len().checked_sub(usize::from(walk.booking.is_some())) else { return false };
        let count_fits =
            if walk.accepted { overlay.queued.len() <= finished } else { overlay.queued.len() == finished };
        let from = finished.saturating_sub(overlay.queued.len());
        let queued_fit = overlay
            .queued
            .iter()
            .zip(walk.priced.iter().zip(&walk.req.legs).skip(from))
            .all(|(row, ((_, fill), leg))| self.admits_queued(row, fill, leg, walk.req.account));
        count_fits && parts_fit && matched_fit && queued_fit
    }

    /// Whether `row` is the markout queued at index `at` with what a leg's match takes: of `account` in one of the
    /// legs' `markets`, the queued markout's but for the open and closed quantities it took and what it matched of them.
    fn admits_matched(&self, at: u64, row: &Markout, account: AccountId, markets: &[MarketId]) -> bool {
        // Only a markout of the account is read, through the index of its own.
        if row.account != account || !self.holds_markout(account, at) {
            return false;
        }
        let position = at.checked_sub(self.markout_base).and_then(|at| usize::try_from(at).ok());
        let Some(queued) = position.and_then(|position| self.markouts.get(position)) else { return false };
        let within = |value: Fixed, most: Fixed| !value.is_negative() && value <= most;
        let taken = moved(queued.open, row.open).zip(moved(queued.closed, row.closed));
        let matched = taken.and_then(|(open, closed)| sum([queued.matched, open, closed]));
        let kept = Markout { matched: row.matched, open: row.open, closed: row.closed, ..queued.clone() };
        row.account == account
            && markets.contains(&row.market)
            && *row == kept
            && within(row.open, queued.open)
            && within(row.closed, queued.closed)
            && row.matched >= queued.matched
            && matched.is_some_and(|most| row.matched <= most)
    }

    /// Whether `row` is the markout a priced `leg` of `account`, filled as `fill` says, queued: due a horizon from now
    /// at the fill's index, of at most the leg's quantity, all of it matched, open or closed, at a notional within the
    /// bound.
    fn admits_queued(&self, row: &Markout, fill: &LegFill, leg: &MultiLeg, account: AccountId) -> bool {
        (row.account, row.market, row.side) == (account, fill.market, leg.side)
            && Some(row.due) == self.now.checked_add(HORIZON_MS)
            && row.price == fill.mid
            && row.qty.is_positive()
            && row.qty <= leg.qty
            && [row.matched, row.open, row.closed].into_iter().all(|part| !part.is_negative() && part <= row.qty)
            && sum([row.matched, row.open, row.closed]) == Some(row.qty)
            && !row.notional.is_negative()
            && in_bound(Some(row.notional))
    }

    /// Whether `parts` are the state's as `walk`'s priced legs leave them (module docs).
    fn admits_parts(&self, parts: &Parts, walk: &MultiOrderWalk) -> bool {
        let account = walk.req.account;
        let (Some(state), Some(params)) = (self.accounts.get(&account), self.params.as_ref()) else { return false };
        let markets: Vec<MarketId> = walk.req.legs.iter().map(|leg| leg.market).collect();
        // Each leg's market, with the most a priced leg's fill moves the position there.
        let legs: BTreeMap<MarketId, Option<Fixed>> = walk
            .req
            .legs
            .iter()
            .enumerate()
            .map(|(at, leg)| (leg.market, (at < walk.priced.len()).then_some(leg.qty)))
            .collect();
        let counter = u64::try_from(walk.priced.len()).ok().and_then(|n| self.next_order_id.checked_add(n));
        // A fill moves cash between the account and the house alone.
        let cash = |balance: Fixed, house: Fixed| balance.raw().checked_add(house.raw());
        let conserved = cash(parts.acct.balance, parts.house_cash).is_some()
            && cash(parts.acct.balance, parts.house_cash) == cash(state.balance, self.house_cash)
            && in_bound(moved(parts.acct.balance, state.balance));
        let top = params.stress_levels.len().saturating_sub(1);
        // A leg's booking under way keeps the position it closes, at no units, until it ends (`book_finish`); an
        // accepted order books nothing.
        let closing = walk.booking.as_ref().filter(|_| !walk.accepted).and_then(|booking| {
            booking.booked.as_ref().filter(|booked| booked.position.is_zero()).map(|_| booking.exec.market)
        });
        parts.covers(account, &markets)
            && counter == Some(parts.next_order_id)
            && parts.standing == self.standing(account)
            && conserved
            && self.admits_account(&parts.acct, state, &legs, closing)
            && parts.markets.iter().all(|part| self.admits_market_part(part, &parts.acct, state, top))
            && result_fits(
                parts.period_result,
                self.period_results.get(&parts.standing).copied(),
                self.legs_settle_debt(),
            )
            && self.volume_fits(parts.volume.as_ref(), self.volumes.get(&account), walk)
            && if self.legs_settle_debt() {
                reversed_fits(parts.reversed.as_ref(), self.reversed_deposits.get(&account))
            } else {
                parts.reversed.as_ref() == self.reversed_deposits.get(&account)
            }
    }

    /// Whether a leg's fill settles its account's debt, selling bets back and writing off what is left: before `V117`,
    /// from which the order settles it once accepted.
    fn legs_settle_debt(&self) -> bool {
        self.protocol_version < ProtocolVersion::V117
    }

    /// Whether `part` is the account `state` as `legs` leave it: all it holds the state's but its balance and, in the
    /// legs' markets, its positions, each moved by at most a priced leg's quantity at an entry a fill leaves, their
    /// open times, one for each position held and none past now, and their levels, each kept or removed, a position at
    /// no units only in `closing`, the market whose booking under way closed it; its bets the state's, less any a debt
    /// sold back.
    fn admits_account(
        &self,
        part: &Account,
        state: &Account,
        legs: &BTreeMap<MarketId, Option<Fixed>>,
        closing: Option<MarketId>,
    ) -> bool {
        let Account {
            balance: _,
            unfinalised_deposits,
            positions,
            opened_at,
            orders,
            levels,
            binaries,
            toxicity_bps,
            toxicity_fraction,
            toxicity_history,
            withdrawal_nonce,
        } = part;
        // Before `V117` debt a close leaves may sell back bets, each whole (`Engine::settle_bad_debt`); from it a leg
        // settles no debt, the order once accepted.
        let bets_fit = if self.legs_settle_debt() {
            binaries.iter().all(|(market, bet)| state.binaries.get(market) == Some(bet))
        } else {
            *binaries == state.binaries
        };
        let kept = *unfinalised_deposits == state.unfinalised_deposits
            && *orders == state.orders
            && bets_fit
            && (*toxicity_bps, *toxicity_fraction, *toxicity_history)
                == (state.toxicity_bps, state.toxicity_fraction, state.toxicity_history)
            && *withdrawal_nonce == state.withdrawal_nonce;
        let outside = |market: &&MarketId| !legs.contains_key(*market);
        let untouched =
            positions.iter().filter(|(m, _)| outside(m)).eq(state.positions.iter().filter(|(m, _)| outside(m)))
                && opened_at.iter().filter(|(m, _)| outside(m)).eq(state.opened_at.iter().filter(|(m, _)| outside(m)))
                && levels.iter().filter(|(m, _)| outside(m)).eq(state.levels.iter().filter(|(m, _)| outside(m)));
        let legs_fit = legs.iter().all(|(market, most)| {
            let (after, before) = (part.position(*market), state.position(*market));
            let qty_fits = match most {
                Some(most) => {
                    moved(after.qty, before.qty).is_some_and(|by| by.raw().unsigned_abs() <= most.raw().unsigned_abs())
                }
                None => after == before,
            };
            // A fill's entry averages the one held with its price, at most twice the input bound, or takes the price.
            let most_entry = before.entry.max(Fixed::MAX_INPUT.mul_int(2)).raw().saturating_add(1);
            let held_fits = positions.get(market).is_none_or(|pos| {
                if pos.qty.is_zero() {
                    closing == Some(*market) && *pos == Position::default()
                } else {
                    pos.entry.is_positive() && pos.entry.raw() <= most_entry
                }
            });
            let held = positions.get(market).is_some_and(|pos| !pos.qty.is_zero());
            // A held position has its open time, none past now (`holding_fee::move_open_time`).
            let opened_fits = match most {
                Some(_) => {
                    held == opened_at.contains_key(market)
                        && opened_at.get(market).is_none_or(|at| (0..=self.now).contains(at))
                }
                None => opened_at.get(market) == state.opened_at.get(market),
            };
            let levels_fit = levels.get(market).is_none_or(|kept| state.levels.get(market) == Some(kept));
            qty_fits && held_fits && opened_fits && levels_fit
        });
        kept && untouched && legs_fit
    }

    /// Whether `part` is its market's as the account's move from `before` to `after` leaves it: its aggregates moved
    /// by the account's position, its guaranteed notional by the account's guaranteed stop, its stress within the
    /// table's top level `top` and the move window's bounds, and its record prices less a trailing stop the legs
    /// released.
    fn admits_market_part(&self, part: &MarketPart, after: &Account, before: &Account, top: usize) -> bool {
        let Some(state) = self.markets.get(&part.id) else { return false };
        let (now_pos, then_pos) = (after.position(part.id), before.position(part.id));
        let qty_moved = moved(now_pos.qty, then_pos.qty);
        let cost_moved = cost(now_pos).zip(cost(then_pos)).and_then(|(now, then)| moved(now, then));
        let guaranteed_moved =
            guaranteed(after, part.id).zip(guaranteed(before, part.id)).and_then(|(now, then)| moved(now, then));
        let peaks_fit =
            match (before.levels.get(&part.id).and_then(|levels| levels.trail), after.levels.contains_key(&part.id)) {
                (Some(trail), false) => {
                    let mut released = state.trail_peaks.clone();
                    released.release(trail.long, trail.since);
                    part.trail_peaks == released
                }
                _ => part.trail_peaks == state.trail_peaks,
            };
        qty_moved.is_some()
            && moved(part.client_qty, state.client_qty) == qty_moved
            && cost_moved.is_some()
            && moved(part.client_cost, state.client_cost) == cost_moved
            && guaranteed_moved.is_some()
            && moved(part.guaranteed_notional, state.guaranteed_notional) == guaranteed_moved
            && stress_fits(&part.stress, &state.stress, top, self.now)
            && peaks_fit
    }

    /// Whether `part` is the account's volume book `state` with what `walk`'s priced legs count, or none once it is
    /// empty: no larger than the engine keeps a book, each amount within the bound, each date from the epoch to now
    /// (an opening lot's to its maturity), each closing lot's matured units within its leg and its quantity, each
    /// lot's notional a unit no more than the state's lots in its market count a unit or a leg's fill there prices at,
    /// and the book's notional no more than the state's and the bound.
    fn volume_fits(&self, part: Option<&AccountVolume>, state: Option<&AccountVolume>, walk: &MultiOrderWalk) -> bool {
        let Some(part) = part else { return true };
        let empty = AccountVolume::default();
        let state = state.unwrap_or(&empty);
        let (now, today) = (self.now, day_of(self.now));
        let amount = |value: Fixed| !value.is_negative() && in_bound(Some(value));
        let total = |book: &AccountVolume| {
            let days = book.days.iter().map(|day| day.volume);
            let opening = book.opening.values().flatten().map(|lot| lot.notional);
            let closing = book.closing.iter().map(|lot| lot.notional);
            sum(days.chain(opening).chain(closing).chain(book.early.iter().map(|count| count.notional)))
        };
        // The most a unit of a lot in `market` counts: a state lot's there, or a priced leg's fill there.
        let per_unit = |market: MarketId| -> Option<Fixed> {
            let opening = state.opening.get(&market).into_iter().flatten().map(|lot| (lot.qty, lot.notional));
            let closing = state.closing.iter().filter(|lot| lot.market == market).map(|lot| (lot.qty, lot.notional));
            let held = opening.chain(closing).filter(|(qty, _)| qty.is_positive());
            let held = held.map(|(qty, notional)| notional.checked_mul_div(Fixed::ONE, qty, Rounding::Up));
            let currency = self.markets.get(&market)?.spec.quote_currency();
            let fills = walk.priced.iter().filter(|(_, fill)| fill.market == market);
            let fills =
                fills.map(|(_, fill)| currency.checked_to_usd(Fixed::MAX_INPUT.mul_int(2), fill.fx, Rounding::Up));
            held.chain(fills).try_fold(Fixed::ZERO, |most, unit| unit.map(|unit| most.max(unit)))
        };
        let unit_fits = |market: MarketId, qty: Fixed, notional: Fixed| {
            let most = per_unit(market).and_then(|unit| unit.checked_mul_div(qty, Fixed::ONE, Rounding::Up));
            if qty.is_zero() { notional.is_zero() } else { most.is_some_and(|most| notional <= most) }
        };
        let sizes = part.days.len() <= state.days.len().max(WINDOW_DAYS) + 1
            && part.opening.values().all(|lots| lots.len() <= MAX_OPENING_LOTS)
            && part.opening.len() <= state.opening.len() + walk.req.legs.len()
            && part.closing.len() <= state.closing.len().max(MAX_CLOSING_LOTS)
            && part.early.len() <= state.early.len();
        let days_fit = part.days.iter().all(|day| (0..=today).contains(&day.day) && amount(day.volume));
        let opening_fit = part.opening.iter().all(|(market, lots)| {
            lots.iter().all(|lot| {
                lot.qty.is_positive()
                    && amount(lot.qty)
                    && amount(lot.notional)
                    && (0..=now.saturating_add(MIN_HOLD_MS)).contains(&lot.matures_at)
                    && unit_fits(*market, lot.qty, lot.notional)
            })
        });
        let closing_fit = part.closing.iter().all(|lot| {
            [lot.leg, lot.matured_leg, lot.qty, lot.notional].into_iter().all(amount)
                && lot.matured_leg <= lot.leg
                && lot.matured_leg <= lot.qty
                && lot.index.is_valid_input()
                && (0..=now).contains(&lot.closed_at)
                && unit_fits(lot.market, lot.qty, lot.notional)
        });
        let early_fit = part
            .early
            .iter()
            .all(|count| amount(count.notional) && (0..=now).contains(&count.due) && (0..=today).contains(&count.day));
        let notional = total(part).zip(total(state).and_then(|then| sum([then, bound()])));
        sizes && days_fit && opening_fit && closing_fit && early_fit && notional.is_some_and(|(now, most)| now <= most)
    }
}

/// Whether `part`, the standing account's period result as the legs leave it, is `state`'s moved by what fills
/// realise: its result by at most the bound, its losses up by at most it, and its write-offs too where `writes_off`,
/// else the state's.
fn result_fits(part: Option<PeriodResult>, state: Option<PeriodResult>, writes_off: bool) -> bool {
    let Some(part) = part else { return state.is_none() };
    let state = state.unwrap_or_default();
    let up =
        |after: Fixed, before: Fixed| moved(after, before).is_some_and(|by| !by.is_negative() && in_bound(Some(by)));
    in_bound(moved(part.realised, state.realised))
        && up(part.losses, state.losses)
        && if writes_off { up(part.written_off, state.written_off) } else { part.written_off == state.written_off }
}

/// Whether `part`, the account's write-off record as the legs leave it, is `state`'s with at most the bound written
/// off more against its newest deposit.
fn reversed_fits(part: Option<&ReversedDeposits>, state: Option<&ReversedDeposits>) -> bool {
    match (part, state) {
        (None, None) => true,
        (Some(part), Some(state)) => {
            let (Some((newest, earlier)), Some((was, before))) =
                (part.deposits.split_last(), state.deposits.split_last())
            else {
                return part == state;
            };
            let up = moved(newest.written_off, was.written_off);
            earlier == before
                && newest.transaction == was.transaction
                && newest.principal == was.principal
                && up.is_some_and(|by| !by.is_negative() && in_bound(Some(by)))
        }
        _ => false,
    }
}

/// Whether `part` is a market's stress state within the table's top level `top`, its floor `state`'s, each time from
/// the epoch to `now`, and its move window no longer than the window keeps, each bucket's mids in time order within the
/// input bound.
fn stress_fits(part: &StressState, state: &StressState, top: usize, now: Millis) -> bool {
    let StressState { level, auto, auto_since, floor, floor_set_at, move_ref, move_window } = part;
    let mid = |mid: Fixed| mid.is_positive() && mid <= Fixed::MAX_INPUT;
    let time = |at: Millis| (0..=now).contains(&at);
    *level <= top
        && *auto <= top
        && time(*auto_since)
        && (*floor, *floor_set_at) == (state.floor, state.floor_set_at)
        && move_ref.is_none_or(|(at, ref_mid)| time(at) && mid(ref_mid))
        && move_window.len() <= state.move_window.len().max(MAX_MOVE_BUCKETS) + 1
        && move_window
            .iter()
            .all(|b| time(b.from) && b.from <= b.to && time(b.to) && mid(b.low) && b.low <= b.high && mid(b.high))
}

/// What `after` is past `before`, when it is in range.
fn moved(after: Fixed, before: Fixed) -> Option<Fixed> {
    after.raw().checked_sub(before.raw()).map(Fixed::from_raw)
}

/// The sum of `values`, when it is in range.
fn sum(values: impl IntoIterator<Item = Fixed>) -> Option<Fixed> {
    values.into_iter().try_fold(Fixed::ZERO, |total, value| total.raw().checked_add(value.raw()).map(Fixed::from_raw))
}

/// The notional bound, an eighth of `Fixed`'s range.
fn bound() -> Fixed {
    Fixed::from_raw(i128::MAX / 8)
}

/// What a position cost, as `Position::cost` works it out, when it is in range.
fn cost(pos: Position) -> Option<Fixed> {
    let (big, small) = if pos.entry.raw().unsigned_abs() >= pos.qty.raw().unsigned_abs() {
        (pos.entry, pos.qty)
    } else {
        (pos.qty, pos.entry)
    };
    big.checked_mul_div(small, Fixed::ONE, Rounding::TowardZero)
}

/// What `acct`'s guaranteed stop in `market` adds to its market's guaranteed notional, as
/// `Engine::guaranteed_contribution` works it out, when it is in range.
fn guaranteed(acct: &Account, market: MarketId) -> Option<Fixed> {
    match (acct.levels.get(&market), acct.positions.get(&market)) {
        (Some(levels), Some(pos)) if levels.guaranteed => match levels.stop_loss {
            Some(level) => {
                let units = pos.qty.raw().checked_abs().map(Fixed::from_raw)?;
                let (big, small) = if units.raw().unsigned_abs() >= level.raw().unsigned_abs() {
                    (units, level)
                } else {
                    (level, units)
                };
                big.checked_mul_div(small, Fixed::ONE, Rounding::Up)
            }
            None => Some(Fixed::ZERO),
        },
        _ => Some(Fixed::ZERO),
    }
}
