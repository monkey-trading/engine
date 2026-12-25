//! What a multi-leg order's legs can change, kept so a refusal puts it all back (`execution::multi`).
//!
//! A fill books its account's position, balance and open times, its market's aggregates, stress state,
//! open flag, trailing-stop record prices and guaranteed notional, house cash, the standing account's
//! emission period result, the account's volume book, write-off record and markouts, the order id counter,
//! the command's fill times, and the indexes derived from them, a released trailing stop's among them. This
//! snapshot holds each of those as it stood before the first leg and restores them through the same recording
//! methods a fill uses, so the state root and the derived indexes see exactly what they would after a command
//! that changed nothing.

use crate::Fixed;
use crate::account::Account;
use crate::deposits::ReversedDeposits;
use crate::emissions::PeriodResult;
use crate::engine::{Engine, Markout};
use crate::event::{Events, Group};
use crate::levels::TrailPeaks;
use crate::stress::StressState;
use crate::toxicity::HORIZON_MS;
use crate::tracked::TrackedMap;
use crate::types::{AccountId, MarketId, OrderId};
use crate::volume_tier::AccountVolume;

/// A leg's market as a fill changes it.
struct MarketUndo {
    id: MarketId,
    open: bool,
    stress: StressState,
    client_qty: Fixed,
    client_cost: Fixed,
    trail_peaks: TrailPeaks,
    guaranteed_notional: Fixed,
}

/// The state a multi-leg order's legs can change, as it stood before the first.
pub(super) struct MultiUndo {
    account: AccountId,
    before: Account,
    markets: Vec<MarketUndo>,
    house_cash: Fixed,
    next_order_id: OrderId,
    /// The account's standing account, whose emission period result the legs' fills join.
    standing: AccountId,
    period_result: Option<PeriodResult>,
    volume: Option<AccountVolume>,
    reversed: Option<ReversedDeposits>,
    /// The queue's length, and the account's markouts already in it, whose quantities a fill matches.
    markouts_len: usize,
    markouts: Vec<(usize, Markout)>,
    /// How many fills the command had booked.
    fill_times: usize,
    /// Whether the account was already noted for the check after the command's fills.
    noted: bool,
}

impl MultiUndo {
    /// The account as it stood before the legs.
    pub(super) fn account_before(&self) -> &Account {
        &self.before
    }
}

impl Engine {
    /// Keeps what a multi-leg order of `account` in `markets` can change.
    pub(super) fn begin_multi(&self, account: AccountId, markets: impl Iterator<Item = MarketId>) -> MultiUndo {
        let market_undo = |id: MarketId| {
            let market = &self.markets[&id];
            MarketUndo {
                id,
                open: market.open,
                stress: market.stress.clone(),
                client_qty: market.client_qty,
                client_cost: market.client_cost,
                trail_peaks: market.trail_peaks.clone(),
                guaranteed_notional: market.guaranteed_notional,
            }
        };
        let standing = self.standing(account);
        MultiUndo {
            account,
            before: self.accounts[&account].clone(),
            markets: markets.map(market_undo).collect(),
            house_cash: self.house_cash,
            next_order_id: self.next_order_id,
            standing,
            period_result: self.period_results.get(&standing).copied(),
            volume: self.volumes.get(&account).cloned(),
            reversed: self.reversed_deposits.get(&account).cloned(),
            fill_times: self.fill_times.len(),
            markouts_len: self.markouts.len(),
            markouts: self
                .markouts_of(account)
                .map(|at| usize::try_from(at - self.markout_base).expect("a queued markout's place"))
                .map(|position| (position, self.markouts[position].clone()))
                .collect(),
            noted: self.filled_accounts.contains(&account),
        }
    }

    /// Puts back what `undo` kept, drops the events of `group`, and re-derives each index the legs
    /// moved from the restored state.
    pub(super) fn rollback_multi(&mut self, undo: MultiUndo, events: &mut Events, group: Group) {
        let MultiUndo { account, before, markets, house_cash, next_order_id, .. } = undo;
        events.discard_group(group);
        *self.accounts.get_mut(&account).expect("the account was credited when the order began") = before;
        self.house_cash = house_cash;
        self.next_order_id = next_order_id;
        restore(&mut self.period_results, undo.standing, undo.period_result);
        self.fill_times.truncate(undo.fill_times);
        restore(&mut self.volumes, account, undo.volume);
        self.record_reversed(account);
        restore(&mut self.reversed_deposits, account, undo.reversed);
        self.record_reversed(account);
        if !undo.noted {
            self.filled_accounts.remove(&account);
        }
        for kept in markets {
            let market = self.markets.get_mut(&kept.id).expect("listed when the order began");
            market.open = kept.open;
            market.stress = kept.stress;
            market.client_qty = kept.client_qty;
            market.client_cost = kept.client_cost;
            market.trail_peaks = kept.trail_peaks;
            market.guaranteed_notional = kept.guaranteed_notional;
            self.record_peaks(kept.id);
            self.index_position(account, kept.id);
            self.record_levels(account, kept.id);
            // A leg that closed or turned the position took its trailing stop out of the trail index.
            self.index_account_trail(account, kept.id);
        }
        self.restore_markouts(account, undo.markouts_len, undo.markouts);
        // The legs' fills moved the volume books the level inputs read; read them again from the books put back.
        self.refresh_level_inputs(account);
    }

    /// Takes the markouts the legs queued off the back of the queue and puts back the quantities they
    /// matched on the account's earlier ones.
    fn restore_markouts(&mut self, account: AccountId, len: usize, kept: Vec<(usize, Markout)>) {
        while self.markouts.len() > len {
            let queued = self.markouts.pop_back().expect("the queue is longer than it was");
            // A fill queues its markout `HORIZON_MS` after now, so behind every earlier one.
            assert!(queued.account == account && queued.due == self.now + HORIZON_MS, "a leg's markout is the newest");
            self.record_markout_change(self.markouts.len());
        }
        for (position, markout) in kept {
            self.markouts[position] = markout;
            self.record_markout_change(position);
        }
        self.rebuild_markout_legs();
        self.rebuild_markout_accounts();
        self.record_counts(account);
    }
}

/// Puts `kept` back at `account`, or removes the entry the legs created.
fn restore<V>(map: &mut TrackedMap<AccountId, V>, account: AccountId, kept: Option<V>) {
    match kept {
        Some(value) => {
            map.insert(account, value);
        }
        None => {
            map.remove(&account);
        }
    }
}
