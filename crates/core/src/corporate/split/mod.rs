//! A split as a walk, which checks everything it scales before it scales any. It checks the market's prices, then
//! each account holding the market or resting an order in it, in account order, one a unit: the position's quantity
//! and entry, its cash in lieu, the account's balance and house cash after it, and each resting order's quantity.
//! Then it checks each pending markout, one a unit, whatever account it is of. A micro-step finds each next account
//! from the market's holders and from the accounts that the trigger index counts as resting an order in the market
//! (`hot_indexes/triggers.rs`). A split any check fails changes nothing but its failure, and blocks its market. Then
//! it scales the market's prices, each account's books and each markout, one a unit, and takes its holders' leaves,
//! one a unit. Same-open dividends have already paid, and later ones are per share held at their own previous close,
//! so no pending entitlement changes units. Cash moves only by the cash in lieu, and USD limits and historical fill
//! notionals keep their values; an account the split leaves flat settles its bad debt.
//!
//! In protocol version `V96` and later, scaling the market's record prices can lose an entry that trailing stops
//! follow (`scale`). The split drops each stop whose entry was lost when it scales that stop's account. The
//! trailing-stop index upkeep skips a stop that no remaining entry covers (`levels::trail`). Once the split has
//! scaled every account and every markout, it builds the market's trailing-stop index again.

mod scale;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::closeout::Site;
use crate::corporate::Adjustment;
use crate::corporate::split::scale::{OVERFLOW, ScaledBooks, SplitTerms, scaled_market, scaled_markout_price};
use crate::engine::Engine;
use crate::event::{CancelReason, Event, Events};
use crate::levels::{LevelsRemoved, PositionLevels};
use crate::machine::work::{Outcome, Step};
use crate::markouts::Markout;
use crate::types::{AccountId, MarketId};

/// Split `id` under way at its ex-date open.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SplitWalk {
    pub(crate) id: String,
    pub(crate) stage: SplitStage,
    /// In the live path, each account's books its check scaled, which its scaling applies.
    #[serde(skip)]
    checked: BTreeMap<AccountId, ScaledBooks>,
    /// In the live path, the accounts holding the market or resting an order in it, taken once, as each pass walks
    /// them in turn.
    #[serde(skip)]
    affected: Option<Vec<AccountId>>,
}

/// Where a split is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SplitStage {
    /// Not yet begun.
    Begin,
    /// Checking each account holding the market or resting an order in it: the last checked, and house cash less the
    /// cash in lieu so far.
    Accounts {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<AccountId>,
        house: Fixed,
    },
    /// Checking each pending markout, at its place in the queue.
    Markouts {
        #[serde(default)]
        at: u64,
    },
    /// Scaling each account: the last scaled, and the record-price entries the market's scaling lost, whose stops
    /// each account's scaling drops.
    Scale {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<AccountId>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        lost: Vec<(bool, u64)>,
    },
    /// Scaling each pending markout of the market, at its place in the queue.
    ScaleMarkouts {
        #[serde(default)]
        at: u64,
    },
    /// Taking its holders' leaves, then the action.
    Forget,
}

impl PartialEq for SplitWalk {
    /// Two walks at one place are equal, whatever the live path kept of its check.
    fn eq(&self, other: &Self) -> bool {
        (&self.id, &self.stage) == (&other.id, &other.stage)
    }
}

impl SplitWalk {
    /// Split `id`, not begun.
    pub(crate) fn new(id: String) -> Self {
        Self { id, stage: SplitStage::Begin, checked: BTreeMap::new(), affected: None }
    }
}

impl Engine {
    /// One step of a split: begun, failing at once on a blocked market or a market price it cannot scale; the next
    /// account checked, a unit's end, failing on the first it cannot scale or whose cash in lieu house cash cannot
    /// take; the next markout checked, a unit's end, failing on the first of the market it cannot scale; once all are
    /// checked, the market's prices scaled; the next account scaled, a unit's end; the next markout scaled, a unit's
    /// end; once all are scaled, the derived indexes kept; the next holder's leaf taken, a unit's end; and once none
    /// is left, the action removed and applied.
    pub(crate) fn step_split(&mut self, task: &mut SplitWalk, events: &mut Events, stepping: bool) -> Step {
        let Some(pending) = self.corporate_actions.get(&task.id) else { return Step::Return(Outcome::Done) };
        let (market, ex_open) = (pending.instruction.market, pending.instruction.ex_open);
        let Adjustment::Split { new_units: new, old_units: old } = pending.instruction.adjustment else {
            return Step::Return(Outcome::Done);
        };
        loop {
            match &mut task.stage {
                SplitStage::Begin => {
                    let checked = match self.markets.get(&market) {
                        Some(state) if state.corporate_action_blocked => {
                            Err("a failed split has blocked this market".to_owned())
                        }
                        Some(state) => scaled_market(state, old, new, ex_open).map(|_| ()),
                        None => Err("unknown corporate action market".to_owned()),
                    };
                    match checked {
                        Ok(()) => task.stage = SplitStage::Accounts { after: None, house: self.house_cash },
                        Err(reason) => return self.fail_split(&task.id, market, reason, events),
                    }
                    continue;
                }
                SplitStage::Accounts { after, house } => {
                    let Some(account) = self.next_split_account(market, *after, &mut task.affected, stepping) else {
                        task.stage = SplitStage::Markouts { at: 0 };
                        continue;
                    };
                    let state = self.markets.get(&market).ok_or("unknown corporate action market".to_owned());
                    let checked = state
                        .and_then(|state| SplitTerms::before(market, state, new, old))
                        .and_then(|terms| self.scale_books(account, &terms))
                        .and_then(|books| {
                            let in_lieu = books.in_lieu.unwrap_or(Fixed::ZERO);
                            let left = house.raw().checked_sub(in_lieu.raw()).ok_or(OVERFLOW)?;
                            Ok((books, Fixed::from_raw(left)))
                        });
                    match checked {
                        Ok((books, left)) => {
                            (*after, *house) = (Some(account), left);
                            if !stepping {
                                task.checked.insert(account, books);
                            }
                        }
                        Err(reason) => return self.fail_split(&task.id, market, reason, events),
                    }
                }
                SplitStage::Markouts { at } => match self.split_markout(*at) {
                    Some(markout) => {
                        if markout.market == market
                            && let Err(reason) = scaled_markout_price(markout.price, old, new)
                        {
                            return self.fail_split(&task.id, market, reason, events);
                        }
                        *at += 1;
                    }
                    None => {
                        // Every check has passed: the market's prices scale first, as each account's books read them.
                        let scaled = self.markets.get(&market).map(|state| scaled_market(state, old, new, ex_open));
                        let Some(Ok((state, lost))) = scaled else {
                            return self.fail_split(&task.id, market, OVERFLOW.into(), events);
                        };
                        self.markets.insert(market, state);
                        self.record_peaks(market);
                        events.push(Event::CorporateSplit {
                            id: task.id.clone(),
                            market,
                            new_units: new,
                            old_units: old,
                        });
                        task.stage = SplitStage::Scale { after: None, lost };
                        continue;
                    }
                },
                SplitStage::Scale { after, lost } => {
                    let Some(account) = self.next_split_account(market, *after, &mut task.affected, stepping) else {
                        task.stage = SplitStage::ScaleMarkouts { at: 0 };
                        continue;
                    };
                    *after = Some(account);
                    let checked = task.checked.remove(&account);
                    self.scale_account((&task.id, market), account, (new, old), checked, lost, events);
                }
                SplitStage::ScaleMarkouts { at } => {
                    let place = usize::try_from(*at).unwrap_or(usize::MAX);
                    let Some(markout) = self.split_markout(*at) else {
                        // Only the split market's derived indexes depend on what changed: its holders follow
                        // `record_position`, and its triggers and markout legs are rebuilt here.
                        self.untracked(|engine| {
                            engine.forget_markout_legs(market);
                            engine.rekey_triggers(market);
                            engine.index_market_trails(market);
                        });
                        task.stage = SplitStage::Forget;
                        continue;
                    };
                    // From `V54` a markout is measured from its fill's index, and matches no fill after a split.
                    if markout.market == market
                        && let Ok(price) = scaled_markout_price(markout.price, old, new)
                    {
                        let markout = self.markouts.get_mut(place).expect("read above");
                        (markout.price, markout.open, markout.closed) = (price, Fixed::ZERO, Fixed::ZERO);
                        self.record_markout_change(place);
                    }
                    *at += 1;
                }
                SplitStage::Forget => {
                    if self.take_holding(&task.id).is_none() {
                        self.corporate_actions.remove(&task.id);
                        events.push(Event::CorporateActionApplied { id: task.id.clone(), market, at: self.now });
                        return Step::Return(Outcome::Done);
                    }
                }
            }
            if stepping {
                return Step::Yield;
            }
        }
    }

    /// Returns the pending markout at `place` in the queue. A micro-step's witness gives the markout because the unit
    /// reads it by its place (`witness::Builder`). The unit also reads the markout's account by address, so the lists
    /// name that account and the witness gives it.
    fn split_markout(&self, place: u64) -> Option<&Markout> {
        let markout = self.markouts.get(usize::try_from(place).unwrap_or(usize::MAX))?;
        let _owner = self.accounts.contains_key(&markout.account);
        Some(markout)
    }

    /// Fails split `id` of `market` for `reason`: a failed split leaves share units ambiguous, so it stays pending with
    /// its failure and its market stops dealing and stays locked.
    fn fail_split(&mut self, id: &str, market: MarketId, reason: String, events: &mut Events) -> Step {
        if let Some(pending) = self.corporate_actions.get_mut(&id.to_owned()) {
            pending.failure = Some(reason.clone());
        }
        if let Some(state) = self.markets.get_mut(&market) {
            state.corporate_action_blocked = true;
        }
        events.push(Event::CorporateActionFailed { id: id.to_owned(), market, at: self.now, reason });
        self.refresh_session(market, events);
        Step::Return(Outcome::Done)
    }

    /// The first account after `after`, or the first, that holds `market` or rests an order in it; in the live path
    /// from `affected`, every such account, which it takes once.
    fn next_split_account(
        &mut self,
        market: MarketId,
        after: Option<AccountId>,
        affected: &mut Option<Vec<AccountId>>,
        stepping: bool,
    ) -> Option<AccountId> {
        if !stepping {
            let accounts = affected.get_or_insert_with(|| self.split_accounts(market));
            let from = after.map_or(0, |after| accounts.partition_point(|account| *account <= after));
            return accounts.get(from).copied();
        }
        let holder = self.next_holder(&Site::Market(market), after);
        let resting = self.hot_indexes.as_ref().and_then(|indexes| indexes.next_resting_owner(market, after));
        holder.into_iter().chain(resting).min()
    }

    /// Every account that holds `market` or rests an order in it, in account order.
    fn split_accounts(&mut self, market: MarketId) -> Vec<AccountId> {
        self.ensure_hot_indexes();
        self.require_decided(market);
        let holders = self.hot_indexes.as_ref().expect("built above").holders.get(&market).into_iter().flatten();
        let resting = self.markets.get(&market).into_iter().flat_map(|state| state.resting.values());
        let accounts: BTreeSet<AccountId> = holders.chain(resting).copied().collect();
        accounts.into_iter().collect()
    }

    /// Scales `account`'s books in the market of split `id`, from `old` into `new` units, as `checked` says, or as the
    /// market's scaled prices give them, `lost` the record-price entries the scaling lost: its position, cash in lieu
    /// and levels, with the market's client totals and resting orders, its resting orders, its volume lots and the
    /// guaranteed notional, recording each change and its events, then settles any bad debt a flat account carries.
    fn scale_account(
        &mut self,
        (id, market): (&str, MarketId),
        account: AccountId,
        (new, old): (u32, u32),
        checked: Option<ScaledBooks>,
        lost: &[(bool, u64)],
        events: &mut Events,
    ) {
        let Some(state) = self.markets.get(&market) else { return };
        let terms = SplitTerms::after(market, state, new, old);
        // Each account was checked against the state it scales from, which no unit since has moved.
        let Some(books) = checked.or_else(|| self.scale_books(account, &terms).ok()) else { return };
        let ScaledBooks { position, balance, in_lieu, orders, linked } = books;
        let (levels, dropped, trail_lost) = match position {
            Some(position) => self.scale_position_levels(account, &terms, position, &state.trail_peaks, lost),
            None => (None, None, false),
        };
        let state = self.markets.get_mut(&market).expect("read above");
        if let Some((held, rounded)) = position {
            state.client_qty = state.client_qty - held.qty + rounded.qty;
            state.client_cost = state.client_cost - held.cost() + rounded.cost();
        }
        for (order_id, _) in orders.iter().filter(|(_, change)| change.is_none()) {
            state.resting.remove(order_id);
        }
        if let Some(amount) = in_lieu {
            self.house_cash = Fixed::from_raw(self.house_cash.raw().saturating_sub(amount.raw()));
        }
        let guaranteed_before = self.guaranteed_contribution(account, market);
        let acct = self.accounts.get_mut(&account).expect("a scaled account exists");
        let held = acct.positions.contains_key(&market);
        match position {
            Some((_, rounded)) if !rounded.qty.is_zero() => drop(acct.positions.insert(market, rounded)),
            Some(_) => {
                acct.positions.remove(&market);
                acct.opened_at.remove(&market);
            }
            None => {}
        }
        if let Some(balance) = balance {
            acct.balance = balance;
        }
        match levels {
            Some(Some(scaled)) => drop(acct.levels.insert(market, scaled)),
            Some(None) => drop(acct.levels.remove(&market)),
            None => {}
        }
        let mut cancelled = Vec::new();
        for (order_id, change) in orders {
            match change {
                Some((kind, qty, levels)) => {
                    let order = acct.orders.get_mut(&order_id).expect("a scaled order rests");
                    (order.kind, order.qty) = (kind, qty);
                    if let Some(levels) = levels {
                        (order.take_profit, order.stop_loss) = (levels.take_profit, levels.stop_loss);
                    }
                }
                None => {
                    acct.orders.remove(&order_id);
                    cancelled.push(order_id);
                }
            }
        }
        let resting: Vec<_> = acct.orders.values().filter(|o| o.market == market).map(|o| o.order_id).collect();
        let guaranteed_after = self.guaranteed_contribution(account, market);
        self.move_guaranteed(market, guaranteed_before, guaranteed_after);
        self.scale_volume_lots(account, market, new, old);
        if held {
            self.record_position(account, market);
        }
        if levels.is_some() {
            // The split moved every price in the market, so each level is keyed again.
            self.record_levels(account, market);
        }
        for order_id in resting.into_iter().chain(cancelled.iter().copied()) {
            self.record_order(account, order_id);
        }
        if let Some(amount) = in_lieu {
            // Realised P&L on the position, like a fill's, so it counts toward emission weight.
            self.record_period_result(account, amount, Fixed::ZERO);
            events.push(Event::CorporateCashInLieu { id: id.to_owned(), market, account, amount });
        }
        events.extend(cancelled.into_iter().map(|order_id| {
            let reason = if linked.contains(&order_id) { CancelReason::Linked } else { CancelReason::Split };
            Event::OrderCancelled { account, order_id, reason }
        }));
        if let Some(PositionLevels { take_profit, stop_loss, trail, guaranteed: guaranteed_stop, .. }) = dropped {
            if let Some(trail) = trail.filter(|_| !trail_lost) {
                self.release_trail(account, market, trail);
            }
            let (trail_bps, reason) = (trail.map(|trail| trail.bps), LevelsRemoved::Split);
            events.push(Event::PositionLevelsRemoved {
                account,
                market,
                take_profit,
                stop_loss,
                trail_bps,
                guaranteed_stop,
                reason,
            });
        }
        if held && self.accounts.get(&account).is_some_and(|acct| acct.positions.is_empty()) {
            // Removing the last position settles any debt the account was waiting to write off.
            self.settle_bad_debt(account, events);
        }
    }
}
