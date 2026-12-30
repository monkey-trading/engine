//! This module holds the edits of a witness that the tests make, and the list of the members that a witness gives.
//! An edit does one of these things:
//!
//! - it leaves out one member that a unit reads;
//! - it changes the witness's encoding of the engine, and replaces the set of parts that the witness leaves out;
//! - it changes one market that the witness gives;
//! - it changes the exit terms that the witness gives.
//!
//! The tests that check each refusal use these edits. No step makes them.

use super::*;

impl Witness {
    /// The witness with the entry at `path` in its engine's encoding left out: a map's entry by its key, or a set's
    /// value, below the engine's fields, as `["accounts", "0x…", "orders", "7"]`; or with the market `["markets", id]`
    /// or the pending markout `["markouts", index]` left out; or with the market's bounds `["bounds", id]` left out as
    /// a witness leaves them out, named and proven held. For the tests that drop each member of a set a unit reads.
    #[doc(hidden)]
    pub fn without(&self, path: &[&str]) -> Option<Witness> {
        let mut witness = self.clone();
        if let ["markouts", index] = path {
            let index: u64 = index.parse().ok()?;
            let at = witness.given.markouts.iter().position(|(held, _)| *held == index)?;
            witness.given.markouts.remove(at);
            return Some(witness);
        }
        if let ["bounds", id] = path {
            let mut engine: serde_json::Value = serde_json::from_slice(&witness.engine).ok()?;
            let bounds = engine.get_mut("operator_bounds")?.as_object_mut()?;
            let removed = ["markups", "launch_bands", "proposed_listings"].into_iter().fold(false, |removed, map| {
                let entry = bounds.get_mut(map).and_then(|map| map.as_object_mut()).and_then(|map| map.remove(*id));
                removed | entry.is_some()
            });
            witness.given.bounds_left.insert(id.parse().ok()?);
            witness.engine = serde_json::to_vec(&engine).expect("a value encodes");
            return removed.then_some(witness);
        }
        // A market leaves with its markout spread, which the witness gives only beside it.
        if let ["markets", id] = path {
            witness.markets = markets::without(&witness.markets, id.parse().ok()?)?.into();
            let mut engine: serde_json::Value = serde_json::from_slice(&witness.engine).ok()?;
            if let Some(spreads) = engine.get_mut("markout_spreads").and_then(|spreads| spreads.as_object_mut()) {
                spreads.remove(*id);
            }
            witness.engine = serde_json::to_vec(&engine).expect("a value encodes");
            return Some(witness);
        }
        let mut engine: serde_json::Value = serde_json::from_slice(&witness.engine).ok()?;
        let (last, parents) = path.split_last()?;
        let parent = parents.iter().try_fold(&mut engine, |node, step| node.get_mut(*step))?;
        let removed = match parent {
            serde_json::Value::Object(map) => map.remove(*last).is_some(),
            serde_json::Value::Array(values) => {
                let before = values.len();
                values.retain(|value| value.as_str() != Some(*last));
                values.len() < before
            }
            _ => false,
        };
        removed.then(|| {
            witness.engine = serde_json::to_vec(&engine).expect("a value encodes");
            witness
        })
    }

    /// Returns the witness with its engine's encoding changed by `change` and its set of parts left out replaced by
    /// `left`, or `None` when the encoding does not decode as JSON. The tests that forge a part use it.
    #[doc(hidden)]
    pub fn forged(&self, change: impl FnOnce(&mut serde_json::Value), left: BTreeSet<Lodging>) -> Option<Witness> {
        let mut engine: serde_json::Value = serde_json::from_slice(&self.engine).ok()?;
        change(&mut engine);
        let mut witness = self.clone();
        witness.engine = serde_json::to_vec(&engine).expect("a value encodes");
        witness.given.lodged_left = left;
        Some(witness)
    }

    /// The witness with the market `id` it gives changed by `change`, its leaf's fields and JSON written from the market
    /// as changed and its peaks given while they hold a record price, or `None` when it gives no such market or its
    /// markets do not decode. For the tests that forge a market.
    #[doc(hidden)]
    pub fn with_market(&self, id: MarketId, change: impl FnOnce(&mut crate::engine::MarketState)) -> Option<Witness> {
        let version = serde_json::from_slice::<serde_json::Value>(&self.engine).ok()?["protocol_version"].clone();
        let version = serde_json::from_value(version).ok()?;
        let mut given = markets::decode(&self.markets).ok()?.markets;
        change(given.get_mut(&id)?);
        let peaks = given.iter().filter(|(_, market)| !market.trail_peaks.is_empty_of_prices()).map(|(id, _)| *id);
        let mut witness = self.clone();
        witness.markets = markets::encode_markets(&given, version, &peaks.collect()).into();
        Some(witness)
    }

    /// The witness with the exit terms it gives changed by `change`. For the tests that forge them.
    #[doc(hidden)]
    pub fn with_terms(&self, change: impl FnOnce(&mut Option<ExitTerms>)) -> Witness {
        let mut witness = self.clone();
        change(&mut witness.given.terms);
        witness
    }

    /// The paths of the entries of the witness's engine below its keyed collections, and of its markets and pending
    /// markouts, as `without` takes them.
    #[doc(hidden)]
    pub fn members(&self) -> Vec<Vec<String>> {
        let Ok(engine) = serde_json::from_slice::<serde_json::Value>(&self.engine) else { return Vec::new() };
        let mut paths: Vec<Vec<String>> = Vec::new();
        let mut under = |path: Vec<String>, node: &serde_json::Value| match node {
            serde_json::Value::Object(map) => {
                paths.extend(map.keys().map(|key| path.iter().cloned().chain([key.clone()]).collect()))
            }
            serde_json::Value::Array(values) => paths.extend(
                values
                    .iter()
                    .filter_map(|value| value.as_str())
                    .map(|value| path.iter().cloned().chain([value.to_owned()]).collect()),
            ),
            _ => {}
        };
        for collection in COLLECTIONS {
            if let Some(node) = engine.get(collection) {
                under(vec![collection.to_owned()], node);
            }
        }
        if let Some(accounts) = engine.get("accounts").and_then(|accounts| accounts.as_object()) {
            for (account, acct) in accounts {
                for inner in ["positions", "orders", "levels", "opened_at", "binaries"] {
                    if let Some(node) = acct.get(inner) {
                        under(vec!["accounts".to_owned(), account.clone(), inner.to_owned()], node);
                    }
                }
            }
        }
        // From `V119`, the custody indexes' entries.
        if let Some(custody) = engine.get("custody_indexes") {
            for (path, inner) in
                [(&["custody_indexes"][..], "legacy"), (&["custody_indexes"][..], "tickets")].into_iter().chain(
                    ["pending", "holds", "above", "by_id", "missing", "unheld"]
                        .map(|inner| (&["custody_indexes", "coverage"][..], inner)),
                )
            {
                let node = path[1..].iter().try_fold(custody, |node, step| node.get(*step)).and_then(|n| n.get(inner));
                if let Some(node) = node {
                    under(path.iter().map(|step| (*step).to_owned()).chain([inner.to_owned()]).collect(), node);
                }
            }
        }
        paths.extend(markets::ids(&self.markets).into_iter().map(|id| vec!["markets".to_owned(), id.to_string()]));
        paths.extend(self.given.markouts.iter().map(|(index, _)| vec!["markouts".to_owned(), index.to_string()]));
        paths
    }
}
