//! From `V54`, the markouts a new fill may match, indexed by account, market, side and leg, so a fill
//! takes from the newest without scanning the queue. The index is derived from the queue and kept
//! with the hot indexes, so it is not state: a markout joins it as it is queued with a quantity left
//! to match, leaves it once matched in full or scored, and the whole index is rebuilt from the queue
//! after recovery or a split.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::{Engine, Markout};
use crate::tracked::TrackedQueue;
use crate::types::{AccountId, MarketId, Side};

/// Which of a markout's quantities left to match a new fill takes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Leg {
    /// What its fill opened, which a later fill's close matches.
    Open,
    /// What its fill closed, which a later fill's open matches.
    Closed,
}

impl Leg {
    fn of(self, markout: &mut Markout) -> &mut Fixed {
        match self {
            Leg::Open => &mut markout.open,
            Leg::Closed => &mut markout.closed,
        }
    }
}

/// The queue indices of the markouts with a quantity of each leg left to match, oldest first.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct MarkoutLegs(BTreeMap<(AccountId, MarketId, Side, Leg), VecDeque<u64>>);

impl MarkoutLegs {
    /// The index of `markouts`, whose front is at queue index `base`.
    pub(crate) fn of_queue(markouts: &TrackedQueue<Markout>, base: u64) -> Self {
        let mut legs = Self::default();
        for (position, markout) in markouts.held() {
            legs.add(markout, base + position as u64);
        }
        legs
    }

    /// Indexes the markout at queue index `at`, the newest indexed.
    fn add(&mut self, markout: &Markout, at: u64) {
        for (leg, left) in [(Leg::Open, markout.open), (Leg::Closed, markout.closed)] {
            if left.is_positive() {
                self.0.entry((markout.account, markout.market, markout.side, leg)).or_default().push_back(at);
            }
        }
    }

    /// The markets that hold an indexed leg.
    fn markets(&self) -> std::collections::BTreeSet<MarketId> {
        self.0.keys().map(|(_, market, _, _)| *market).collect()
    }

    /// Forgets every markout of `market`, whose quantities a split zeroed.
    fn forget_market(&mut self, market: MarketId) {
        self.0.retain(|(_, held, _, _), _| *held != market);
    }

    /// Forgets the markout at queue index `at` as it leaves the queue, the oldest it can hold.
    fn retire(&mut self, markout: &Markout, at: u64) {
        for leg in [Leg::Open, Leg::Closed] {
            let key = (markout.account, markout.market, markout.side, leg);
            if let Some(queue) = self.0.get_mut(&key)
                && queue.front() == Some(&at)
            {
                queue.pop_front();
                if queue.is_empty() {
                    self.0.remove(&key);
                }
            }
        }
    }
}

impl Engine {
    /// Indexes the markout just queued, which `newest` says went in behind every other; one that went
    /// in ahead of others moved their queue indices, so the index is rebuilt.
    pub(super) fn index_markout(&mut self, newest: bool) {
        let base = self.markout_base;
        let Some(indexes) = self.hot_indexes.as_mut() else { return };
        match self.markouts.back().filter(|_| newest) {
            Some(markout) => indexes.markout_legs.add(markout, base + self.markouts.len() as u64 - 1),
            None => indexes.markout_legs = MarkoutLegs::of_queue(&self.markouts, base),
        }
    }

    /// The markets that hold an indexed markout leg: a check for tests, which cannot reach the index.
    #[doc(hidden)]
    pub fn markout_leg_markets(&self) -> std::collections::BTreeSet<MarketId> {
        self.hot_indexes.as_ref().map(|indexes| indexes.markout_legs.markets()).unwrap_or_default()
    }

    /// Rebuilds the index of the markouts that can still be matched from the queue, as after a rollback
    /// of a multi-leg order's legs.
    pub(crate) fn rebuild_markout_legs(&mut self) {
        self.rebuild_markout_legs_over(&BTreeMap::new());
    }

    /// Rebuilds the index of the markouts that can still be matched from the queue, with each markout `over` holds,
    /// by its queue index, in place of the queue's: a micro-stepped multi-order's index, its overlay over the state.
    pub(crate) fn rebuild_markout_legs_over(&mut self, over: &BTreeMap<u64, Markout>) {
        let base = self.markout_base;
        // The queue as it is, untracked: the index is derived, and a step rebuilds it from the markouts it lists.
        let mut legs = MarkoutLegs::default();
        for (position, markout) in self.markouts.held() {
            let at = base + position as u64;
            legs.add(over.get(&at).unwrap_or(markout), at);
        }
        if let Some(indexes) = self.hot_indexes.as_mut() {
            indexes.markout_legs = legs;
        }
    }

    /// Forgets the markouts of `market`, whose quantities a split zeroed.
    pub(crate) fn forget_markout_legs(&mut self, market: MarketId) {
        if let Some(indexes) = self.hot_indexes.as_mut() {
            indexes.markout_legs.forget_market(market);
        }
    }

    /// Forgets the markout `pop_markout` just took from the front of the queue.
    pub(super) fn retire_markout(&mut self, markout: &Markout) {
        // From `V9`, which `V54` follows, the pop moved the front's index up past it.
        let at = self.markout_base - 1;
        if let Some(indexes) = self.hot_indexes.as_mut() {
            indexes.markout_legs.retire(markout, at);
        }
    }

    /// The queue index of the markout `match_one` would take from for a new fill of `account` in `market` on
    /// `side`: the newest of the other side's that holds a `leg` quantity, while it is not yet due.
    pub(super) fn match_target(&self, (account, market, side): (AccountId, MarketId, Side), leg: Leg) -> Option<u64> {
        self.require_markouts(account);
        let legs = &self.hot_indexes.as_ref()?.markout_legs.0;
        let at = *legs.get(&(account, market, side.opposite(), leg))?.back()?;
        let markout = self.markouts.get(usize::try_from(at.checked_sub(self.markout_base)?).ok()?)?;
        (markout.due > self.now).then_some(at)
    }

    /// Takes from the `leg` quantity of the newest of `account`'s markouts in `market` on the other side, as much
    /// of `left`, a new fill on `side`'s quantity still to match, as it holds, and returns the quantity of it taken
    /// from a markout whose fill was at `index`, which it, and the new fill, count as matched; `None` once nothing
    /// is left to match or no markout within the horizon, not yet due, holds any. A close-out passes no index and
    /// matches nothing. A fill takes from markouts newest first, one a call, the next the back of the lists' queue
    /// for its key.
    pub(super) fn match_one(
        &mut self,
        (account, market, side): (AccountId, MarketId, Side),
        left: &mut Fixed,
        index: Option<Fixed>,
        leg: Leg,
    ) -> Option<Fixed> {
        if !left.is_positive() {
            return None;
        }
        self.require_markouts(account);
        self.ensure_hot_indexes();
        let key = (account, market, side.opposite(), leg);
        let (now, base) = (self.now, self.markout_base);
        let legs = &mut self.hot_indexes.as_mut().expect("ensured above").markout_legs.0;
        let queue = legs.get_mut(&key)?;
        let position = queue.back().and_then(|at| usize::try_from(at.checked_sub(base)?).ok());
        let Some(markout) = position.and_then(|position| self.markouts.get_mut(position)).filter(|m| m.due > now)
        else {
            // The newest has fallen due, so every older one has too.
            legs.remove(&key);
            return None;
        };
        let price = markout.price;
        let remaining = leg.of(markout);
        let taken = (*remaining).min(*left);
        *remaining -= taken;
        let emptied = remaining.is_zero();
        *left -= taken;
        let mut matched = Fixed::ZERO;
        if index == Some(price) {
            markout.matched += taken;
            matched = taken;
        }
        if emptied {
            queue.pop_back();
            if queue.is_empty() {
                legs.remove(&key);
            }
        }
        if taken.is_positive() {
            self.record_markout_change(position.expect("found above"));
        }
        Some(matched)
    }
}
