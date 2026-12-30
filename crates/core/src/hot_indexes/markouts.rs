//! Each account's pending markouts, by queue index, so its count leaf (`merkle::counts`) and a multi-leg order's undo
//! read only its own (`execution::undo`). Derived from the queue, kept by each change to it, and rebuilt with the
//! other indexes. Under a micro-step's witness the queue holds only the markouts the witness gives, each at its place,
//! and the index holds those (`witness`).

use std::collections::{BTreeMap, BTreeSet};

use crate::account::EntryKind;
use crate::engine::{Engine, Markout};
use crate::hot_indexes::HotIndexes;
use crate::tracked::{Missing, TrackedQueue, missing};
use crate::types::AccountId;

impl HotIndexes {
    /// Indexes `account`'s markout at queue index `at`.
    pub(crate) fn add_markout(&mut self, account: AccountId, at: u64) {
        self.markouts_by_account.entry(account).or_default().insert(at);
    }

    /// Forgets `account`'s markout at queue index `at`.
    pub(crate) fn remove_markout(&mut self, account: AccountId, at: u64) {
        if let Some(held) = self.markouts_by_account.get_mut(&account) {
            held.remove(&at);
            if held.is_empty() {
                self.markouts_by_account.remove(&account);
            }
        }
    }
}

/// The queue indices of each account's markouts in `queue`, whose front is at index `base`.
pub(crate) fn markouts_by_account(queue: &TrackedQueue<Markout>, base: u64) -> BTreeMap<AccountId, BTreeSet<u64>> {
    let mut by_account: BTreeMap<AccountId, BTreeSet<u64>> = BTreeMap::new();
    for (position, markout) in queue.held() {
        by_account.entry(markout.account).or_default().insert(base + position as u64);
    }
    by_account
}

impl Engine {
    /// Ends the step if a micro-step's witness left out any of `account`'s pending markouts, which a read of the
    /// account's markouts would miss (`witness::entries`). A witness builder's trial records each such read.
    pub(crate) fn require_markouts(&self, account: AccountId) {
        if self.markouts_left.contains_key(&account) {
            missing(Missing::AccountEntry { account, kind: EntryKind::Markout, key: None });
        }
        if let Some(probe) = self.hot_indexes.as_ref().and_then(|indexes| indexes.probe.as_ref()) {
            probe.record(Some(account), EntryKind::Markout, None);
        }
    }

    /// How many pending markouts `account` holds, with those a witness left out, as its count leaf counts them.
    pub(crate) fn markout_count(&self, account: AccountId) -> usize {
        let left = self.markouts_left.get(&account).map_or(0, |left| *left as usize);
        self.held_markouts(account).count() + left
    }

    /// The queue indices of `account`'s pending markouts, oldest first.
    pub(crate) fn markouts_of(&self, account: AccountId) -> impl Iterator<Item = u64> + '_ {
        self.require_markouts(account);
        self.held_markouts(account)
    }

    /// The queue indices of `account`'s pending markouts the queue holds, oldest first: from the index once it is
    /// built, and otherwise from the queue.
    fn held_markouts(&self, account: AccountId) -> impl Iterator<Item = u64> + '_ {
        let indexed = self.hot_indexes.as_ref().map(|indexes| indexes.markouts_by_account.get(&account));
        let scanned = indexed.is_none().then(|| {
            let base = self.markout_base;
            self.markouts
                .held()
                .filter(move |(_, markout)| markout.account == account)
                .map(move |(position, _)| base + position as u64)
        });
        indexed.flatten().into_iter().flatten().copied().chain(scanned.into_iter().flatten())
    }

    /// Whether the markout at queue index `at` is one of `account`'s: from the index once it is built, and otherwise
    /// from the queue.
    pub(crate) fn holds_markout(&self, account: AccountId, at: u64) -> bool {
        self.require_markouts(account);
        if let Some(indexes) = self.hot_indexes.as_ref() {
            return indexes.markouts_by_account.get(&account).is_some_and(|held| held.contains(&at));
        }
        let position = at.checked_sub(self.markout_base).and_then(|at| usize::try_from(at).ok());
        position.and_then(|position| self.markouts.held_at(position)).is_some_and(|m| m.account == account)
    }

    /// Rebuilds each account's markouts from the queue, after a change that moved their indices.
    pub(crate) fn rebuild_markout_accounts(&mut self) {
        let by_account = markouts_by_account(&self.markouts, self.markout_base);
        if let Some(indexes) = self.hot_indexes.as_mut() {
            indexes.markouts_by_account = by_account;
        }
    }

    /// Indexes the markout at queue index `at`, which joined the queue's back, or rebuilds the index when it went in
    /// ahead of others and moved their indices.
    pub(crate) fn index_markout_account(&mut self, account: AccountId, at: u64, at_back: bool) {
        if !at_back {
            return self.rebuild_markout_accounts();
        }
        if let Some(indexes) = self.hot_indexes.as_mut() {
            indexes.add_markout(account, at);
        }
    }
}
