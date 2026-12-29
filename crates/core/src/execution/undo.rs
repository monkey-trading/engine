//! What a multi-leg order's legs can change, kept so a refusal puts it all back (`execution::multi`).
//!
//! A fill books its account's position, balance and open times, its market's aggregates, stress state,
//! open flag, trailing-stop record prices and guaranteed notional, house cash, the standing account's
//! emission period result, the account's volume book, write-off record and markouts, the order id counter,
//! the command's fill times, and the indexes derived from them, a released trailing stop's among them. This
//! snapshot holds each of those as it stood before the first leg and restores them through the same recording
//! methods a fill uses, so the state root and the derived indexes see exactly what they would after a command
//! that changed nothing. A micro-step's legs keep the same parts in the continuation's overlay (`overlay`),
//! written and put back through the same methods. Before `V117` a leg that leaves the account with no position and
//! negative cash also sells its bets back in their binary markets, which these parts do not hold, and the logs of
//! those versions replay with that sale left in place; from `V117` a leg settles no debt (`execution::multi`).

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::account::Account;
use crate::deposits::ReversedDeposits;
use crate::emissions::PeriodResult;
use crate::engine::{Engine, Markout};
use crate::event::Events;
use crate::levels::TrailPeaks;
use crate::stress::StressState;
use crate::toxicity::HORIZON_MS;
use crate::tracked::TrackedMap;
use crate::types::{AccountId, MarketId, OrderId};
use crate::volume_tier::AccountVolume;

/// A leg's market as a fill changes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MarketPart {
    pub(super) id: MarketId,
    pub(super) open: bool,
    pub(super) stress: StressState,
    pub(super) client_qty: Fixed,
    pub(super) client_cost: Fixed,
    pub(super) trail_peaks: TrailPeaks,
    pub(super) guaranteed_notional: Fixed,
}

/// Everything but the markouts a multi-leg order's legs can change, as it stands at one point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Parts {
    pub(crate) account: AccountId,
    pub(super) acct: Account,
    pub(super) markets: Vec<MarketPart>,
    pub(super) house_cash: Fixed,
    pub(super) next_order_id: OrderId,
    /// The account's standing account, whose emission period result the legs' fills join.
    pub(super) standing: AccountId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) period_result: Option<PeriodResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) volume: Option<AccountVolume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reversed: Option<ReversedDeposits>,
    /// Whether the account is noted for the check after the command's fills.
    #[serde(default)]
    pub(super) noted: bool,
}

/// The state a multi-leg order's legs can change, as it stood before the first.
pub(super) struct MultiUndo {
    parts: Parts,
    /// The queue's length, and the account's markouts already in it, whose quantities a fill matches.
    markouts_len: usize,
    markouts: Vec<(usize, Markout)>,
    /// How many fills the command had booked.
    fill_times: usize,
}

impl Parts {
    /// Whether these are the parts of `account`'s legs in `markets`, each market once.
    pub(crate) fn covers(&self, account: AccountId, markets: &[MarketId]) -> bool {
        self.account == account && self.markets.iter().map(|market| market.id).eq(markets.iter().copied())
    }

    /// The account as it stands in these parts.
    pub(crate) fn account(&self) -> &Account {
        &self.acct
    }
}

impl MultiUndo {
    /// The account as it stood before the legs.
    pub(super) fn account_before(&self) -> &Account {
        self.parts.account()
    }
}

impl Engine {
    /// Keeps what a multi-leg order of `account` in `markets` can change.
    pub(super) fn begin_multi(&self, account: AccountId, markets: impl Iterator<Item = MarketId>) -> MultiUndo {
        MultiUndo {
            parts: self.capture_parts(account, markets),
            fill_times: self.fill_times.len(),
            markouts_len: self.markouts.len(),
            markouts: self
                .markouts_of(account)
                .map(|at| usize::try_from(at - self.markout_base).expect("a queued markout's place"))
                .map(|position| (position, self.markouts[position].clone()))
                .collect(),
        }
    }

    /// What a multi-leg order of `account` in `markets` can change but its markouts, as it stands now.
    pub(crate) fn capture_parts(&self, account: AccountId, markets: impl Iterator<Item = MarketId>) -> Parts {
        let market_part = |id: MarketId| {
            let market = &self.markets[&id];
            MarketPart {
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
        Parts {
            account,
            acct: self.accounts[&account].clone(),
            markets: markets.map(market_part).collect(),
            house_cash: self.house_cash,
            next_order_id: self.next_order_id,
            standing,
            period_result: self.period_results.get(&standing).copied(),
            volume: self.volumes.get(&account).cloned(),
            reversed: self.reversed_deposits.get(&account).cloned(),
            noted: self.filled_accounts.noted.contains(account),
        }
    }

    /// Puts back what `undo` kept, drops the events of the order's group, and re-derives each index the legs
    /// moved from the restored state.
    pub(super) fn rollback_multi(&mut self, undo: MultiUndo, events: &mut Events) {
        events.discard_group();
        self.restore_parts(&undo.parts);
        self.fill_times.truncate(undo.fill_times);
        self.restore_markouts(undo.parts.account, undo.markouts_len, undo.markouts);
        // The legs' fills moved the volume books the level inputs read; read them again from the books put back.
        self.refresh_level_inputs(undo.parts.account);
    }

    /// Sets everything `parts` holds to it, through the recording methods a fill uses, and re-derives each index
    /// over the account's positions and levels in its markets from the state it leaves.
    pub(crate) fn restore_parts(&mut self, parts: &Parts) {
        let account = parts.account;
        // Each stop the state holds now leaves the trail index first, since `parts` may hold none there.
        for kept in &parts.markets {
            self.unindex_account_trail(account, kept.id);
        }
        *self.accounts.get_mut(&account).expect("the account was credited when the order began") = parts.acct.clone();
        self.house_cash = parts.house_cash;
        self.next_order_id = parts.next_order_id;
        restore(&mut self.period_results, parts.standing, parts.period_result);
        restore(&mut self.volumes, account, parts.volume.clone());
        self.record_reversed(account);
        restore(&mut self.reversed_deposits, account, parts.reversed.clone());
        self.record_reversed(account);
        if parts.noted {
            self.filled_accounts.noted.insert(account);
        } else {
            self.filled_accounts.noted.remove(account);
        }
        for kept in &parts.markets {
            let market = self.markets.get_mut(&kept.id).expect("listed when the order began");
            market.open = kept.open;
            market.stress = kept.stress.clone();
            market.client_qty = kept.client_qty;
            market.client_cost = kept.client_cost;
            market.trail_peaks = kept.trail_peaks.clone();
            market.guaranteed_notional = kept.guaranteed_notional;
            self.record_peaks(kept.id);
            self.index_position(account, kept.id);
            self.record_levels(account, kept.id);
            // A leg that closed or turned the position took its trailing stop out of the trail index.
            self.index_account_trail(account, kept.id);
        }
    }

    /// Takes the markouts the legs queued off the back of the queue and puts back the quantities they
    /// matched on the account's earlier ones.
    fn restore_markouts(&mut self, account: AccountId, len: usize, kept: Vec<(usize, Markout)>) {
        while self.markouts.len() > len {
            let queued = self.pop_back_markout().expect("the queue is longer than it was");
            // A fill queues its markout `HORIZON_MS` after now, so behind every earlier one.
            assert!(queued.account == account && queued.due == self.now + HORIZON_MS, "a leg's markout is the newest");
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
