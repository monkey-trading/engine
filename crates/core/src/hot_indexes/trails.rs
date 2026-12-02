//! The trailing-stop index, from `V96`: each market's trailing stops grouped by the record price entry
//! that covers them (`levels::peaks`), so a price visits only the groups it can reach. Stops covered by
//! one entry share a best, so their stops order by their trail alone, and a group is keyed at the index
//! mid its tightest stop first can fire from. It is derived: rebuilt from the accounts' trails and
//! their market's entries, and changed with them (`levels::trail`).

use std::collections::{BTreeMap, BTreeSet};

use crate::Fixed;
use crate::levels::{Merged, stop_at, trail_reach};
use crate::types::{AccountId, MarketId};

#[derive(Debug, Default)]
pub(crate) struct TrailIndex {
    sides: BTreeMap<(MarketId, bool), SideTrails>,
}

/// One side of a market: its groups by entry `seq`, and the mid each group's tightest stop is reached from.
#[derive(Debug, Default)]
struct SideTrails {
    /// The close-spread ceiling, in bps, the keys were computed at.
    ceiling: Option<i64>,
    groups: BTreeMap<u64, Group>,
    /// A long's group is reached by a mid at or below its key, a short's by one at or above it.
    keys: BTreeSet<(Fixed, u64)>,
}

#[derive(Debug)]
struct Group {
    best: Fixed,
    /// Each stop's trail in bps and account, tightest first.
    stops: BTreeSet<(i64, AccountId)>,
    key: Fixed,
}

impl SideTrails {
    /// The mid a group whose best is `best` and whose tightest stop trails `tightest` bps is reached from.
    fn key_of(&self, long: bool, best: Fixed, tightest: i64) -> Fixed {
        trail_reach(long, stop_at(long, best, tightest), self.ceiling)
    }

    /// Takes `seq`'s group out of the keys, and puts it back under the key its stops now give, unless it
    /// holds none.
    fn rekey(&mut self, long: bool, seq: u64) {
        let Some(group) = self.groups.get(&seq) else { return };
        self.keys.remove(&(group.key, seq));
        let Some(&(tightest, _)) = group.stops.first() else {
            self.groups.remove(&seq);
            return;
        };
        let key = self.key_of(long, group.best, tightest);
        self.groups.get_mut(&seq).expect("found above").key = key;
        self.keys.insert((key, seq));
    }
}

impl TrailIndex {
    /// Keys the market's sides at `ceiling`, again if it moved.
    pub(crate) fn set_ceiling(&mut self, market: MarketId, ceiling: Option<i64>) {
        for long in [true, false] {
            if self.sides.contains_key(&(market, long)) {
                self.side(market, long, ceiling);
            }
        }
    }

    /// Replaces the groups `merged` popped with one at its `seq` at price `best`, holding their stops.
    pub(crate) fn merge(&mut self, market: MarketId, long: bool, ceiling: Option<i64>, merged: &Merged, best: Fixed) {
        let side = self.side(market, long, ceiling);
        let mut stops = BTreeSet::new();
        for seq in &merged.popped {
            let Some(group) = side.groups.remove(seq) else { continue };
            side.keys.remove(&(group.key, *seq));
            // Small into large, so a run of new extremes costs each stop one move per doubling.
            let (small, large) =
                if group.stops.len() > stops.len() { (stops, group.stops) } else { (group.stops, stops) };
            stops = large;
            stops.extend(small);
        }
        if !stops.is_empty() {
            side.groups.insert(merged.seq, Group { best, stops, key: best });
            side.keys.insert((best, merged.seq));
            side.rekey(long, merged.seq);
        }
    }

    /// Adds the stop of `account` trailing `bps` to the group at `seq`, whose entry has price `best`.
    pub(crate) fn add(
        &mut self,
        market: MarketId,
        long: bool,
        ceiling: Option<i64>,
        seq: u64,
        best: Fixed,
        stop: (i64, AccountId),
    ) {
        let side = self.side(market, long, ceiling);
        match side.groups.get_mut(&seq) {
            Some(group) => {
                group.stops.insert(stop);
            }
            None => {
                side.groups.insert(seq, Group { best, stops: BTreeSet::from([stop]), key: best });
                side.keys.insert((best, seq));
            }
        }
        side.rekey(long, seq);
    }

    /// Takes the stop out of the group at `seq`, which goes with its last stop.
    pub(crate) fn remove(&mut self, market: MarketId, long: bool, seq: u64, stop: (i64, AccountId)) {
        let Some(side) = self.sides.get_mut(&(market, long)) else { return };
        if let Some(group) = side.groups.get_mut(&seq) {
            group.stops.remove(&stop);
        }
        side.rekey(long, seq);
    }

    /// The accounts whose trailing stop in `market` a mid of `mid` may reach, in no order.
    pub(crate) fn reached(&self, market: MarketId, mid: Fixed) -> Vec<AccountId> {
        let mut accounts = Vec::new();
        for long in [true, false] {
            let Some(side) = self.sides.get(&(market, long)) else { continue };
            let groups: Box<dyn Iterator<Item = &(Fixed, u64)>> = if long {
                Box::new(side.keys.range((mid, 0)..))
            } else {
                Box::new(side.keys.range(..=(mid, u64::MAX)))
            };
            for (_, seq) in groups {
                let group = &side.groups[seq];
                for &(bps, account) in &group.stops {
                    let key = side.key_of(long, group.best, bps);
                    if if long { mid > key } else { mid < key } {
                        break;
                    }
                    accounts.push(account);
                }
            }
        }
        accounts
    }

    /// Forgets the market's stops, for a rebuild of them.
    pub(crate) fn clear_market(&mut self, market: MarketId) {
        self.sides.remove(&(market, true));
        self.sides.remove(&(market, false));
    }

    /// The market's side, keyed again at `ceiling` if it was keyed at another.
    fn side(&mut self, market: MarketId, long: bool, ceiling: Option<i64>) -> &mut SideTrails {
        let side = self.sides.entry((market, long)).or_default();
        if side.ceiling != ceiling {
            side.ceiling = ceiling;
            let seqs: Vec<u64> = side.groups.keys().copied().collect();
            seqs.into_iter().for_each(|seq| side.rekey(long, seq));
        }
        side
    }
}

#[cfg(test)]
impl TrailIndex {
    /// Test-only: every stop with the group, best and key it is indexed at, and the keys without a group.
    pub(crate) fn snapshot(&self) -> Vec<(MarketId, bool, u64, Fixed, Fixed, i64, AccountId)> {
        let mut stops = Vec::new();
        for ((market, long), side) in &self.sides {
            let keyed: BTreeSet<u64> = side.keys.iter().map(|(_, seq)| *seq).collect();
            assert_eq!(keyed, side.groups.keys().copied().collect(), "every group is keyed once");
            for (seq, group) in &side.groups {
                assert!(!group.stops.is_empty(), "an empty group is removed");
                for (bps, account) in &group.stops {
                    stops.push((*market, *long, *seq, group.best, group.key, *bps, *account));
                }
            }
        }
        stops
    }
}
