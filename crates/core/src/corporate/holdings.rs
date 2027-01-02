//! From `V118`, a corporate action's snapshot per holder: a capture writes each holder's quantity to a leaf keyed by
//! the action's id and the account (`merkle::corporate`), and the action's own leaf keeps its instruction and how
//! many holders it took, so no step of the timeline carries a whole snapshot. A dividend pays from those leaves, and
//! an action that completes takes its holders' leaves with it.
//!
//! A read of all of one action's holders goes through `TrackedMap::counted_range`, which records it as a read of as
//! many holders as the action's leaf counts. A step's witness therefore gives every one of those holders, checked
//! against that count (`witness::Class::CountedGroup`). A walk instead reads one holding in each unit, through
//! `TrackedMap::first_in`, and the witness gives each such holding alone, as a member of a counted walk.
//!
//! `V118`'s activation splits each snapshot captured before it into those leaves, one holder a unit of its command,
//! in the order of the actions' ids and then the accounts (`Engine::split_next_holder`); until its walk ends, an
//! action it has yet to finish keeps the rest of its snapshot in its own leaf.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Included, Unbounded};
use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::Engine;
use crate::types::AccountId;

/// While `V118`'s activation splits the snapshots captured before it: the action whose snapshot it splits next.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct SnapshotSplit {
    pub(crate) action: String,
}

impl Engine {
    /// The quantities action `id`'s capture took, by account, under either layout: none before its capture.
    pub fn captured_quantities(&self, id: &str) -> Vec<(AccountId, Fixed)> {
        let Some(pending) = self.corporate_actions.get(id) else { return Vec::new() };
        let mut quantities: Vec<_> =
            pending.quantities.iter().flatten().map(|(account, quantity)| (*account, *quantity)).collect();
        if pending.holders.is_some() {
            // An action the activation is splitting keeps the rest of its snapshot in its own leaf.
            let in_leaves = self.corporate_holdings.counted_range(id, self.holders_in_leaves(id), holdings_of(id));
            quantities.extend(in_leaves.map(|((_, account), quantity)| (*account, *quantity)));
            quantities.sort_unstable_by_key(|(account, _)| *account);
        }
        quantities
    }

    /// How many of action `id`'s holders have leaves of their own, as its leaf counts them: every holder its capture
    /// took but those the activation has yet to split out of its snapshot; none before its capture.
    fn holders_in_leaves(&self, id: &str) -> u64 {
        let Some(pending) = (*self.corporate_actions).get(id) else { return 0 };
        let rest = pending.quantities.as_ref().map_or(0, |rest| rest.len() as u64);
        pending.holders.map_or(0, |holders| holders.saturating_sub(rest))
    }

    /// Whether the engine holds all of action `id`'s holders that have leaves of their own, as its leaf counts them,
    /// for a step's witness, which gives an action's holders whole for a read of them as a group (`witness`).
    fn holders_given(&self, id: &str) -> bool {
        (*self.corporate_holdings).range(holdings_of(id)).count() as u64 == self.holders_in_leaves(id)
    }

    /// The pending actions whose holders the engine does not hold as many of as their leaves count, for a step's
    /// witness, which then refuses a unit that reads them (`witness`).
    pub(crate) fn holders_left_out(&self) -> BTreeSet<String> {
        (*self.corporate_actions).keys().filter(|id| !self.holders_given(id)).cloned().collect()
    }

    /// The first holding of action `id` after `after`'s, or its first, under either layout: a walk's next holder,
    /// recorded as one read.
    pub(super) fn next_holding(&self, id: &str, after: Option<AccountId>) -> Option<(AccountId, Fixed)> {
        let pending = self.corporate_actions.get(id)?;
        let from = after.map_or(Unbounded, Excluded);
        let snapshot = pending.quantities.as_ref().and_then(|held| held.range((from, Unbounded)).next());
        let first = (id.to_owned(), AccountId([0; 20]));
        let from = after.map_or(Included(first), |account| Excluded((id.to_owned(), account)));
        let relaid = pending
            .holders
            .and_then(|_| self.corporate_holdings.first_in((from, Included((id.to_owned(), AccountId([0xff; 20]))))));
        let snapshot = snapshot.map(|(account, quantity)| (*account, *quantity));
        let relaid = relaid.map(|((_, account), quantity)| (*account, *quantity));
        snapshot.into_iter().chain(relaid).min_by_key(|(account, _)| *account)
    }

    /// Removes action `id`'s first holding, under either layout, and returns it.
    pub(super) fn take_holding(&mut self, id: &str) -> Option<(AccountId, Fixed)> {
        let (account, quantity) = self.next_holding(id, None)?;
        let id = id.to_owned();
        let in_snapshot =
            self.corporate_actions[&id].quantities.as_ref().is_some_and(|held| held.contains_key(&account));
        if in_snapshot {
            let pending = self.corporate_actions.get_mut(&id).expect("read above");
            pending.quantities.as_mut().expect("read above").remove(&account);
        } else {
            self.corporate_holdings.remove(&(id, account));
        }
        Some((account, quantity))
    }

    /// At `V118`'s activation: starts splitting the snapshots captured before it into per-holder leaves, one holder a
    /// unit of the command's early phase, if any action holds one. Corporate actions need `V23`, from which an
    /// activation applies in that phase.
    pub(crate) fn start_snapshot_split(&mut self) {
        self.snapshot_split = self.next_snapshot(None).map(|action| SnapshotSplit { action });
    }

    /// Moves the next holder of the snapshot the activation splits into its leaf, and returns whether the walk goes on.
    /// The first unit of an action counts its holders into its leaf; the one that moves its last, or finds it empty,
    /// leaves it no snapshot, and the walk goes on to the next action holding one.
    pub(crate) fn split_next_holder(&mut self) -> bool {
        let Some(SnapshotSplit { action }) = self.snapshot_split.take() else { return false };
        let pending = self.corporate_actions.get_mut(&action).expect("the walk splits a pending action");
        // An action stays pending until its boundary, and no boundary passes inside the activation's command.
        let quantities = pending.quantities.as_mut().expect("the walk splits a snapshot captured before it");
        pending.holders.get_or_insert(quantities.len() as u64);
        let moved = quantities.pop_first();
        let done = quantities.is_empty();
        if done {
            pending.quantities = None;
        }
        if let Some((account, quantity)) = moved {
            self.corporate_holdings.insert((action.clone(), account), quantity);
        }
        let next = if done { self.next_snapshot(Some(&action)) } else { Some(action) };
        self.snapshot_split = next.map(|action| SnapshotSplit { action });
        self.snapshot_split.is_some()
    }

    /// The first action after `after`, or the first of all, that keeps a snapshot in its own leaf.
    fn next_snapshot(&self, after: Option<&str>) -> Option<String> {
        let from = after.map_or(Unbounded, |id| Excluded(id.to_owned()));
        self.corporate_actions
            .range((from, Unbounded))
            .find(|(_, pending)| pending.quantities.is_some())
            .map(|(id, _)| id.clone())
    }
}

/// Action `id`'s holders as `holdings` holds them, by account, for a witness's encoding of the actions it gives.
pub(crate) fn holders_of<'a>(
    holdings: &'a BTreeMap<(String, AccountId), Fixed>,
    id: &str,
) -> impl Iterator<Item = (&'a AccountId, &'a Fixed)> {
    holdings.range(holdings_of(id)).map(|((_, account), quantity)| (account, quantity))
}

/// The keys an action's holdings can take, from the first to the last.
fn holdings_of(id: &str) -> RangeInclusive<(String, AccountId)> {
    (id.to_owned(), AccountId([0; 20]))..=(id.to_owned(), AccountId([0xff; 20]))
}

/// The holdings' encoding in the engine's: by action id, then by account, as a pre-`V118` snapshot nests them.
pub(crate) mod encoding {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::Fixed;
    use crate::tracked::TrackedMap;
    use crate::types::AccountId;

    /// Writes the holdings nested by action id.
    /// Error cases:
    /// - the serializer's own
    pub(crate) fn serialize<S: Serializer>(
        holdings: &TrackedMap<(String, AccountId), Fixed>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut nested: BTreeMap<&str, BTreeMap<AccountId, Fixed>> = BTreeMap::new();
        for ((id, account), quantity) in holdings.iter() {
            nested.entry(id.as_str()).or_default().insert(*account, *quantity);
        }
        nested.serialize(serializer)
    }

    /// Reads holdings written nested by action id.
    /// Error cases:
    /// - an encoding that is not a map of action ids to maps of accounts to quantities
    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<TrackedMap<(String, AccountId), Fixed>, D::Error> {
        let nested = BTreeMap::<String, BTreeMap<AccountId, Fixed>>::deserialize(deserializer)?;
        let flat = nested
            .into_iter()
            .flat_map(|(id, holders)| {
                holders.into_iter().map(move |(account, quantity)| ((id.clone(), account), quantity))
            })
            .collect::<BTreeMap<_, _>>();
        Ok(TrackedMap::from(flat))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::corporate::{Adjustment, CorporateAction, CorporateEntitlement};
    use crate::protocol::ProtocolVersion;

    /// A snapshot as a test writes it: each holder's address byte and whole quantity, or none before a capture.
    type Snapshot<'a> = Option<&'a [(u8, i64)]>;

    /// A dividend `id`, captured with `quantities` as a snapshot of its own when some are given.
    fn pending(id: &str, quantities: Snapshot) -> CorporateEntitlement {
        let adjustment = Adjustment::Dividend { gross_per_unit: Fixed::ONE, withholding_rate: Fixed::ZERO };
        let instruction = CorporateAction { id: id.into(), market: 3, previous_close: 1, ex_open: 2, adjustment };
        let quantities = quantities
            .map(|held| held.iter().map(|(byte, qty)| (AccountId([*byte; 20]), Fixed::from_int(*qty))).collect());
        CorporateEntitlement { instruction, quantities, failure: None, holders: None }
    }

    #[test]
    fn the_walk_moves_one_holder_a_unit_counts_an_empty_snapshot_and_passes_an_uncaptured_action() {
        let mut engine = Engine { protocol_version: ProtocolVersion::V118, ..Engine::default() };
        let snapshots: [(&str, Snapshot); 4] =
            [("a", Some(&[(2, 1), (1, -3)])), ("b", None), ("c", Some(&[])), ("d", Some(&[(1, 5)]))];
        for (id, quantities) in snapshots {
            engine.corporate_actions.insert(id.into(), pending(id, quantities));
        }
        engine.start_snapshot_split();
        let mut units = 1;
        while engine.split_next_holder() {
            units += 1;
            // Between units the action under way keeps the count and the rest of its snapshot.
            let action = &engine.snapshot_split.as_ref().expect("under way").action;
            assert!(engine.corporate_actions[action].quantities.is_some(), "{action}");
        }
        // Two holders of `a`, the empty snapshot of `c` and the holder of `d`.
        assert_eq!(units, 4);
        assert_eq!(engine.snapshot_split, None);
        let counts: Vec<_> = engine.corporate_actions.values().map(|p| (p.holders, p.quantities.is_some())).collect();
        assert_eq!(counts, [(Some(2), false), (None, false), (Some(0), false), (Some(1), false)]);
        let account = |byte| AccountId([byte; 20]);
        assert_eq!(engine.captured_quantities("a"), [(account(1), Fixed::from_int(-3)), (account(2), Fixed::ONE)]);
        assert_eq!(engine.captured_quantities("d"), [(account(1), Fixed::from_int(5))]);
        assert!(engine.captured_quantities("b").is_empty() && engine.captured_quantities("c").is_empty());

        // The holdings encode nested by action, and decode to themselves.
        let encoded = serde_json::to_value(&engine).unwrap();
        let a = serde_json::json!({ account(1).to_string(): "-3", account(2).to_string(): "1" });
        let d = serde_json::json!({ account(1).to_string(): "5" });
        assert_eq!(encoded["corporate_holdings"], serde_json::json!({ "a": a, "d": d }));
        let decoded: Engine = serde_json::from_value(encoded).unwrap();
        assert_eq!(*decoded.corporate_holdings, *engine.corporate_holdings);
    }

    #[test]
    fn an_activation_with_no_snapshot_starts_no_walk() {
        let mut engine = Engine { protocol_version: ProtocolVersion::V118, ..Engine::default() };
        engine.corporate_actions.insert("b".into(), pending("b", None));
        engine.start_snapshot_split();
        assert_eq!(engine.snapshot_split, None);
        assert!(!engine.split_next_holder());
    }
}
