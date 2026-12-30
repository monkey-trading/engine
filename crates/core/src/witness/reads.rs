//! The check of each read a step's unit made against the classes of the kind of leaf it read (`classes`): a read by
//! key names an address the lists close over or a key the part decides, a set's size is a committed one, a read of
//! every member of a set given whole finds every member there, and a read of a group finds the whole group.

use alloy_primitives::B256;
use serde::de::DeserializeOwned;

use crate::engine::Engine;
use crate::machine::{Read, ReadMode};
use crate::merkle::{
    account_key, award_key, corporate_action_key, corporate_holding_key, corporate_reference_key, credited_ref_key,
    custody_index_key, deposit_key, deposit_transaction_key, distribution_key, eligibility_key, emission_ledger_key,
    entitlement_key, held_deposit_key, legacy_deposit_key, note_holding_key, note_redemption_key, pending_deposit_key,
    period_result_key, request_bucket_key, request_nonce_key, reversed_deposits_key, session_key_key, staked_key,
    staking_reference_key, sub_account_key, toxicity_score_key, volume_key, withdrawal_queue_key,
};
use crate::types::AccountId;
use crate::witness::WitnessError;
use crate::witness::classes::{Class, LeafKind, collection_kind};
use crate::witness::part::Part;
use crate::witness::state::{Checked, decided};

/// The collections whose size the remaining-state leaf commits, or which a witness gives whole.
const COUNTED: [&str; 17] = [
    "accounts",
    "awards",
    "corporate_actions",
    "credited_refs",
    "deposits",
    "distributions",
    "entitlements",
    "held_deposits",
    "legacy_deposits",
    "markouts",
    "note_queue",
    "pending_deposits",
    "period_results",
    "staked",
    "staking_refs",
    "markets",
    "markout_spreads",
];

/// Checks each of a unit's reads against its kind's classes.
/// Error cases:
/// - a read of a collection no kind of leaf holds, or by a mode its kind's classes do not allow
/// - a read by key, first or last of an address no list names, closed over families, or of a key the witness's part
///   does not decide or holds but the engine given does not
/// - a read of the size of a set the root does not commit
/// - a read of every member of a set given whole that the witness gives only some of
/// - a read of a group whose members the witness does not give as many of as the group's leaf counts, which a walk's
///   step through the group is not
pub(super) fn check(engine: &Engine, reads: &[Read], checked: &Checked, part: &Part) -> Result<(), WitnessError> {
    for read in reads {
        let unclassed =
            || WitnessError::Unclassed { collection: read.collection.to_owned(), mode: format!("{:?}", read.mode) };
        let kind = collection_kind(read.collection).ok_or_else(unclassed)?;
        if !kind.modes().contains(&read.mode) {
            return Err(unclassed());
        }
        match read.mode {
            ReadMode::Len if !COUNTED.contains(&read.collection) => {
                return Err(WitnessError::Uncounted(read.collection.to_owned()));
            }
            ReadMode::Len => {}
            ReadMode::Iteration if kind.classes().contains(&Class::CountedGroup) => group(read, checked)?,
            ReadMode::Iteration => whole(engine, kind, read.collection)?,
            ReadMode::Key | ReadMode::First | ReadMode::Last => {
                if let Some(key) = &read.key {
                    keyed(kind, read.collection, key, checked, part)?;
                }
            }
        }
    }
    Ok(())
}

/// Checks a read of every member of a set: one the witness gives whole must hold every member.
fn whole(engine: &Engine, kind: LeafKind, collection: &str) -> Result<(), WitnessError> {
    let classes = kind.classes();
    let given_whole = classes.contains(&Class::Whole) || classes.contains(&Class::ContiguousQueue);
    let missing = match collection {
        "corporate_actions" => engine.corporate_actions.missing(),
        "awards" => engine.awards.missing(),
        "note_queue" => engine.notes.as_ref().map_or(0, |notes| notes.queue.missing()),
        // The queue's places are checked as they are read.
        _ => 0,
    };
    if given_whole && missing > 0 {
        return Err(WitnessError::Incomplete(collection.to_owned()));
    }
    Ok(())
}

/// Checks a read of one group's members, which names the group: before the unit the witness gave as many as the
/// group's own leaf counted, a corporate action's holders as its leaf counted them, which a payment then removes. A
/// walk's step instead names the holding it reached (`TrackedMap::first_in`), or none when it reached none, and is
/// a counted walk's (`Class::CountedWalk`).
fn group(read: &Read, checked: &Checked) -> Result<(), WitnessError> {
    let walked = match read.key.as_deref() {
        Some(key) => parse::<(String, AccountId)>(key).is_some(),
        None => read.entries == 0,
    };
    if walked {
        return Ok(());
    }
    let id: String = read.key.as_deref().and_then(parse).ok_or_else(|| malformed(read.collection))?;
    if checked.holders_left_out.contains(&id) {
        return Err(WitnessError::Incomplete(read.collection.to_owned()));
    }
    Ok(())
}

/// Checks a read that named `key`.
fn keyed(kind: LeafKind, collection: &str, key: &str, checked: &Checked, part: &Part) -> Result<(), WitnessError> {
    let classes = kind.classes();
    if classes.contains(&Class::MarketKeyed) || kind == LeafKind::Markout {
        // Every committed market is given; a markout's place is checked as it is read.
        return Ok(());
    }
    if classes.contains(&Class::AccountKeyed) {
        let account: AccountId = parse(key).ok_or_else(|| malformed(collection))?;
        if checked.closure.contains(&account) {
            return Ok(());
        }
        if !classes.contains(&Class::PointLookup) {
            return Err(WitnessError::Unlisted(account));
        }
    }
    let leaf = leaf_key(collection, key).ok_or_else(|| malformed(collection))?;
    decided(part, &checked.leaves, leaf).map(drop)
}

/// The key of the leaf a read of `collection` at `key`, a key's JSON as a read names it, is of.
pub(crate) fn leaf_key(collection: &str, key: &str) -> Option<B256> {
    let account = || parse::<AccountId>(key);
    let text = || parse::<String>(key);
    let number = || parse::<u64>(key);
    Some(match collection {
        "accounts" => account_key(account()?),
        "request_nonces" => request_nonce_key(account()?),
        "request_buckets" => request_bucket_key(account()?),
        "period_results" => period_result_key(account()?),
        "entitlements" => entitlement_key(account()?),
        "emission_ledgers" => emission_ledger_key(account()?),
        "staked" => staked_key(account()?),
        "distributions" => distribution_key(account()?),
        "session_keys" => session_key_key(account()?),
        "toxicity_scores" => toxicity_score_key(account()?),
        "volumes" => volume_key(account()?),
        "eligibility" => eligibility_key(account()?),
        "reversed_deposits" => reversed_deposits_key(account()?),
        "sub_accounts" => sub_account_key(account()?),
        "note_holdings" => note_holding_key(account()?),
        "credited_refs" => credited_ref_key(&text()?),
        "staking_refs" => staking_reference_key(&text()?),
        "corporate_actions" => corporate_action_key(&text()?),
        "corporate_refs" => corporate_reference_key(&text()?),
        "corporate_holdings" => {
            let (id, account) = parse::<(String, AccountId)>(key)?;
            corporate_holding_key(&id, account)
        }
        "deposits" => deposit_key(&text()?),
        "deposit_transactions" => deposit_transaction_key(&text()?),
        "legacy_deposits" => legacy_deposit_key(&text()?),
        "held_deposits" => held_deposit_key(&text()?),
        "pending_deposits" => pending_deposit_key(&text()?),
        "withdrawal_queue" => withdrawal_queue_key(number()?),
        "withdrawal_approvals" => parse::<B256>(key)?,
        "awards" => award_key(number()?),
        "note_queue" => note_redemption_key(number()?),
        collection => custody_index_key(collection, key)?,
    })
}

/// A key from its JSON.
fn parse<T: DeserializeOwned>(key: &str) -> Option<T> {
    serde_json::from_str(key).ok()
}

/// The refusal of a read whose key does not parse as its collection's.
fn malformed(collection: &str) -> WitnessError {
    WitnessError::Malformed(format!("a read of {collection} names a key of another kind"))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;
    use crate::witness::state::Checked;

    /// An iteration of the holdings naming `key`, covering `entries`.
    fn read(key: Option<String>, entries: u64) -> Read {
        Read { collection: "corporate_holdings", mode: ReadMode::Iteration, key, entries }
    }

    #[test]
    fn a_group_read_needs_the_whole_group_while_a_walk_through_it_does_not() {
        let checked = Checked {
            hashes: crate::witness::part::Part::Empty.hashes(),
            leaves: BTreeMap::new(),
            closure: BTreeSet::new(),
            weights: [0; 2],
            holders_left_out: BTreeSet::from(["partial".to_owned()]),
        };
        let group = |id: &str| read(Some(serde_json::to_string(id).expect("an id encodes")), 2);
        assert!(matches!(super::group(&group("partial"), &checked), Err(WitnessError::Incomplete(_))));
        assert!(super::group(&group("whole"), &checked).is_ok());
        let holding = serde_json::to_string(&("partial", AccountId([1; 20]))).expect("a holding encodes");
        assert!(super::group(&read(Some(holding), 1), &checked).is_ok(), "a walk's step names its holding");
        assert!(super::group(&read(None, 0), &checked).is_ok(), "a walk that reached no holding");
        assert!(matches!(super::group(&read(None, 3), &checked), Err(WitnessError::Malformed(_))));
    }
}
