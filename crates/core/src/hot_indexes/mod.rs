//! Derived indexes over positions, triggers and, before `V119`, custody receipt coverage, excluded from
//! state and rebuilt from it after recovery: each market's holders, the trigger books, the pending
//! receipts and the live receipts above the finalised frontier with the deposit ids none holds.
//!
//! They serve every protocol version without changing its events or roots: a price visits the holders
//! of its market rather than every account, and its triggered orders keep order-id priority, a limit
//! the spread keeps from filling included. They take memory in proportion to the positions and resting
//! orders, and their rebuild at recovery costs in proportion to that state.

use std::collections::{BTreeMap, BTreeSet};

use crate::access::AccessDeposit;
use crate::account::Probe;
use crate::custody_indexes::ReceiptCoverage;
use crate::engine::Engine;
use crate::protocol::ProtocolVersion;
use crate::toxicity::MarkoutLegs;
use crate::types::{AccountId, MarketId};

mod decided;
mod levels;
mod markouts;
pub(crate) use levels::{AccountInputs, AccountLevels, LevelIndex, MarketInputs, MarketLevels};
mod trails;
mod triggers;
pub(crate) use triggers::reach;
use triggers::{Triggers, Walked};

#[derive(Debug, Default)]
pub(crate) struct HotIndexes {
    pub(crate) holders: BTreeMap<MarketId, BTreeSet<AccountId>>,
    /// Before `V119`, the receipt coverage, rebuilt from every receipt; from it the state commits it
    /// (`custody_indexes`) and this stays empty. Boxed, as the engine is held on small stacks.
    pub(crate) coverage: Box<ReceiptCoverage>,
    triggers: BTreeMap<MarketId, Triggers>,
    /// A copy of the orders that a price triggers in one market, for a micro-step that takes them one a unit
    /// (`HotIndexes::next_triggered`). The copy is `None` before a walk's first search and after the walk ends. It is
    /// also `None` after a limit or stop order enters that market's book, and after the book is re-keyed.
    walked: Option<Walked>,
    /// Pending deposit references by beneficiary; the house's are under `None`.
    pub(crate) pending: BTreeMap<Option<AccountId>, BTreeSet<String>>,
    /// Pending references a retry could settle: the house's and declared accounts'.
    pub(crate) retryable: BTreeSet<String>,
    /// From `V54`, the markouts a new fill may match (`toxicity::legs`).
    pub(crate) markout_legs: MarkoutLegs,
    /// Each account's pending markouts, by queue index (`markouts`).
    pub(crate) markouts_by_account: BTreeMap<AccountId, BTreeSet<u64>>,
    /// From `V94`, each owner's sub-accounts by index (`sub_accounts`), so reading an account's standing family
    /// derives no address.
    pub(crate) sub_accounts: BTreeMap<AccountId, Vec<(u8, AccountId)>>,
    /// From `V79`, the take-profit and stop-loss levels by key (`levels`).
    pub(crate) levels: LevelIndex,
    /// Whether a micro-step's witness left out an account's orders, so the books hold only some of the orders the
    /// accounts given rest, and a read of a book ends the step (`HotIndexes::triggered`).
    pub(crate) orders_left_out: bool,
    /// The record of a witness builder's trial, or `None` outside one. The indexes take the record from the accounts'
    /// orders. It records each read of a market's resting orders and of an account's pending markouts. It also records
    /// each query, at a market, of an index built from the accounts (`hot_indexes::decided`, `account::Probe`).
    pub(crate) probe: Option<Probe>,
    /// The accounts whose positions a micro-step's witness left out, at least one position each. No market's holder set
    /// contains these accounts, so a walk of every holder visits them from this set (`Engine::next_holder`). The set is
    /// empty in the live engine and in a witness builder's trial.
    pub(crate) positions_left_out: BTreeSet<AccountId>,
    /// The accounts that a micro-step's witness gave in part, whose entries at a market may be undecided there. The
    /// live engine has none (`Engine::require_decided`).
    pub(crate) partial: Vec<AccountId>,
}

impl Engine {
    /// Rebuilds the derived indexes a deserialized engine lacks, as its next command would, for a
    /// reader that uses restored state before applying anything, and keys every account in the
    /// close-out index before the first command.
    pub fn restore_indexes(&mut self) {
        self.ensure_hot_indexes();
        self.rebuild_closeout_index();
    }

    /// Restores transient indexes from authoritative state once after construction or recovery.
    pub(crate) fn ensure_hot_indexes(&mut self) {
        self.untracked(Self::ensure_hot_indexes_upkeep);
    }

    /// Restores the transient indexes but the level index, which `ensure_level_index` builds once a reader needs it:
    /// for a micro-step's engine, whose unit seldom reads a level, while keying every level costs a search each.
    pub(crate) fn build_indexes_but_levels(&mut self) {
        self.untracked(|engine| {
            if engine.hot_indexes.is_none() {
                engine.hot_indexes = Some(engine.build_hot_indexes());
            }
        });
    }

    /// The transient indexes with the level index, for a reader of the level index.
    pub(crate) fn ensure_level_index(&mut self) {
        self.ensure_hot_indexes();
        self.untracked(|engine| {
            if !engine.level_index_built() {
                engine.index_all_levels();
            }
        });
    }

    /// Whether the level index holds every level and trailing stop in state, so its upkeep keeps it.
    pub(crate) fn level_index_built(&self) -> bool {
        self.hot_indexes.as_ref().is_some_and(|indexes| indexes.levels.built)
    }

    /// `ensure_hot_indexes`'s work, which runs untracked.
    fn ensure_hot_indexes_upkeep(&mut self) {
        if self.hot_indexes.is_none() {
            self.hot_indexes = Some(self.build_hot_indexes());
            self.index_all_levels();
        }
    }

    /// Whether the position, trigger and markout-leg indexes equal what `restore_indexes` would
    /// rebuild from state: a check for tests, which cannot reach the indexes.
    #[doc(hidden)]
    pub fn indexes_match_restore(&self) -> bool {
        let (Some(kept), rebuilt) = (self.hot_indexes.as_ref(), self.build_hot_indexes()) else { return false };
        let held = |indexes: &HotIndexes| {
            indexes
                .holders
                .iter()
                .filter(|(_, held)| !held.is_empty())
                .map(|(m, h)| (*m, h.clone()))
                .collect::<Vec<_>>()
        };
        held(kept) == held(&rebuilt)
            && kept.keyed_triggers() == rebuilt.keyed_triggers()
            && kept.markout_legs == rebuilt.markout_legs
            && kept.sub_accounts == rebuilt.sub_accounts
    }

    fn build_hot_indexes(&self) -> HotIndexes {
        let mut indexes = HotIndexes::default();
        // From `V119` the state commits the receipt coverage; before it the coverage is rebuilt here by the walks
        // `V119`'s activation takes one receipt a unit (`custody_indexes::build`).
        if self.custody_indexes.is_none() {
            let checkpoint = self.custody_checkpoint;
            let base = checkpoint.map_or(0, |checkpoint| checkpoint.deposit_count);
            let coverage = &mut indexes.coverage;
            **coverage = ReceiptCoverage::from_base(base);
            for (reference, recorded) in self.deposits.iter() {
                coverage.adopt_live(reference, recorded, checkpoint);
            }
            for recorded in self.deposits.values() {
                coverage.adopt_reversed(recorded, checkpoint, base);
            }
            // The exclusion moves to the highest live id: the principal of the missing ids past it stays out of the
            // terms until the cursor passes them; with no live receipt every missing id is past it.
            coverage.track_live_max();
        }
        // A market's book is keyed once it rests an order (`Engine::index_order`), so one resting none reads nothing of
        // its spec here; a step's engine keys the markets its witness gives (`TrackedMap::left_out`).
        for (id, market) in (*self.markets).iter() {
            if !market.resting.is_empty() {
                indexes.key_triggers(*id, self.least_fill_rate(*id), std::iter::empty());
            }
        }
        for (account, state) in self.accounts.iter() {
            indexes.orders_left_out |= state.orders.left().is_some_and(|left| left.probe.is_none());
            indexes.probe = indexes.probe.take().or_else(|| state.orders.probe().cloned());
            if state.positions.left().is_some_and(|left| left.probe.is_none() && left.count > Some(0)) {
                indexes.positions_left_out.insert(*account);
            }
            if decided::in_part(state) {
                indexes.partial.push(*account);
            }
            for (market, _) in state.positions.given() {
                indexes.holders.entry(*market).or_default().insert(*account);
            }
            for (_, order) in state.orders.given() {
                indexes.order(*account, order, true);
            }
        }
        for (reference, deposit) in self.pending_deposits.iter() {
            indexes.pending.entry(deposit.account).or_default().insert(reference.clone());
            if deposit.account.is_none_or(|account| self.declared(account)) {
                indexes.retryable.insert(reference.clone());
            }
        }
        if self.protocol_version >= ProtocolVersion::V54 {
            indexes.markout_legs = MarkoutLegs::of_queue(&self.markouts, self.markout_base);
        }
        indexes.markouts_by_account = markouts::markouts_by_account(&self.markouts, self.markout_base);
        for (sub, link) in self.sub_accounts.iter() {
            indexes.sub_accounts.entry(link.owner).or_default().push((link.index, *sub));
        }
        indexes.sub_accounts.values_mut().for_each(|subs| subs.sort_unstable());
        indexes
    }

    /// Records a reference entering (`insert`) or leaving the pending set, at the same boundary as
    /// the authoritative map.
    pub(crate) fn index_pending(&mut self, deposit: &AccessDeposit, insert: bool) {
        let declared = deposit.account.is_none_or(|account| self.declared(account));
        let Some(indexes) = self.hot_indexes.as_mut() else { return };
        let reference = &deposit.chain_ref;
        if insert {
            indexes.pending.entry(deposit.account).or_default().insert(reference.clone());
            if declared {
                indexes.retryable.insert(reference.clone());
            }
            return;
        }
        if let Some(references) = indexes.pending.get_mut(&deposit.account) {
            references.remove(reference);
            if references.is_empty() {
                indexes.pending.remove(&deposit.account);
            }
        }
        indexes.retryable.remove(reference);
    }

    /// Makes a newly declared account's pending deposits retryable.
    pub(crate) fn index_declaration(&mut self, account: AccountId) {
        let Some(indexes) = self.hot_indexes.as_mut() else { return };
        if let Some(references) = indexes.pending.get(&Some(account)) {
            indexes.retryable.extend(references.iter().cloned());
        }
    }

    /// Keeps membership aligned with the net position after every fill.
    pub(crate) fn index_position(&mut self, account: AccountId, market: MarketId) {
        let Some(indexes) = self.hot_indexes.as_mut() else { return };
        let holders = indexes.holders.entry(market).or_default();
        let moved = if self.accounts.get(&account).is_some_and(|state| state.positions.contains_key(&market)) {
            holders.insert(account).then_some(1i64)
        } else {
            holders.remove(&account).then_some(-1)
        };
        // From `V116` the market's leaf counts its holders.
        if let Some(moved) = moved.filter(|_| self.protocol_version >= ProtocolVersion::V116)
            && let Some(state) = self.markets.get_mut(&market)
        {
            state.count_holders(moved);
        }
    }
}

#[cfg(test)]
mod tests;
