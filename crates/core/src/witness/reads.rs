//! The check of each read a step's unit made against the classes of the kind of leaf it read (`classes`): a read by
//! key names an address the lists close over or a key the part decides, a set's size is a committed one, a read of
//! every member of a set given whole finds every member there, and a read of a group finds the whole group.

use alloy_primitives::B256;
use serde::de::DeserializeOwned;

use crate::engine::Engine;
use crate::machine::{Read, ReadMode};
use crate::merkle::Lodging;
use crate::merkle::{
    account_key, award_key, corporate_action_key, corporate_holding_key, corporate_reference_key, credited_ref_key,
    custody_index_key, deposit_key, deposit_transaction_key, distribution_key, eligibility_key, emission_ledger_key,
    entitlement_key, held_deposit_key, held_record_key, legacy_deposit_key, note_holding_key, note_redemption_key,
    pending_deposit_key, period_result_key, request_bucket_key, request_nonce_key, reversed_deposits_key,
    session_key_key, staked_key, staking_reference_key, sub_account_key, toxicity_score_key, volume_key,
    withdrawal_queue_key,
};
use crate::types::AccountId;
use crate::witness::WitnessError;
use crate::witness::classes::{Class, LeafKind, collection_kind};
use crate::witness::part::Part;
use crate::witness::state::{Checked, decided};

/// The collections whose size the remaining-state leaf commits, or which a witness gives whole.
const COUNTED: [&str; 16] = [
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
/// - a read of custody state other than by key that the witness cannot give whole (`custody_whole`)
/// - a held read and a queued read whose leaf the witness gives as the other kind (`keyed`)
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
            ReadMode::Iteration => {
                whole(engine, kind, read.collection)?;
                custody_whole(engine, kind, read)?;
            }
            ReadMode::Key | ReadMode::First | ReadMode::Last => {
                if let Some(key) = &read.key {
                    // A part read before it has a leaf of its own is in the remaining state, which the witness gives.
                    if kind == LeafKind::Lodged && !parse::<Lodging>(key).is_some_and(|read| engine.is_lodged(&read)) {
                        continue;
                    }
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

/// Checks a read of custody state other than by key against what the witness gives.
///
/// The step rejects the activation build, the one unit that walks the receipts or the legacy credits. Every other read
/// of them other than by key therefore reads every entry, and the witness must give every entry. A walk's step through
/// the pending or held deposits identifies the entry it reached, or reached no entry. A read of every pending or held
/// deposit identifies no entry and covers each one given, so the witness must then give them all. The custody indexes
/// commit no count of their entries. The step therefore rejects a read of a custody index that covers an entry and
/// identifies none. No custody command makes such a read. The read tracker records a read that covers no entry in the
/// same way as a walk's step that reached no entry. A read of every pending or held deposit, or of every entry of a
/// custody index, therefore passes when it covers no entry.
/// Error cases:
/// - a read of the receipts or legacy credits while the witness leaves one out
/// - a read of every pending or held deposit that covers an entry, while the witness leaves one out
/// - a read of every entry of a custody index that covers an entry the witness gives
fn custody_whole(engine: &Engine, kind: LeafKind, read: &Read) -> Result<(), WitnessError> {
    let every = read.key.is_none() && read.entries > 0;
    let missing = match kind {
        LeafKind::Receipt => engine.deposits.missing(),
        LeafKind::LegacyPrincipal => engine.legacy_deposits.missing(),
        LeafKind::PendingDeposit if every => engine.pending_deposits.missing(),
        LeafKind::HeldDeposit if every => engine.held_deposits.missing(),
        LeafKind::AboveFrontier
        | LeafKind::ReceiptsAtId
        | LeafKind::PendingReceipt
        | LeafKind::MissingRun
        | LeafKind::UnheldPrincipal
        | LeafKind::WithdrawalTicket => usize::from(every),
        _ => 0,
    };
    if missing > 0 {
        return Err(WitnessError::Incomplete(read.collection.to_owned()));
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
    if classes.contains(&Class::MarketKeyed) || matches!(kind, LeafKind::Markout | LeafKind::MarketBounds) {
        // The remaining state names every market, and a read of one the witness leaves out ends the step
        // (`TrackedMap::left_out`); a markout's place is checked as it is read; and a market's bounds are given or
        // proven held and left out, against the count of their leaves the remaining state commits.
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
    let present = decided(part, &checked.leaves, leaf)?;
    // A held read and a queued read whose leaf the witness gives as the other kind are rejected. A held read is also
    // decided by the held deposit's record leaf.
    let own = match collection {
        "held_deposits" => {
            let reference: String = parse(key).ok_or_else(|| malformed(collection))?;
            decided(part, &checked.leaves, held_record_key(&reference))?;
            checked.held.contains(&leaf)
        }
        "withdrawal_queue" => checked.queued.contains(&leaf),
        _ => true,
    };
    if present && !own {
        return Err(WitnessError::Omitted(leaf));
    }
    Ok(())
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
        "lodged" => parse::<Lodging>(key)?.key(),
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
            held: BTreeSet::new(),
            queued: BTreeSet::new(),
        };
        let group = |id: &str| read(Some(serde_json::to_string(id).expect("an id encodes")), 2);
        assert!(matches!(super::group(&group("partial"), &checked), Err(WitnessError::Incomplete(_))));
        assert!(super::group(&group("whole"), &checked).is_ok());
        let holding = serde_json::to_string(&("partial", AccountId([1; 20]))).expect("a holding encodes");
        assert!(super::group(&read(Some(holding), 1), &checked).is_ok(), "a walk's step names its holding");
        assert!(super::group(&read(None, 0), &checked).is_ok(), "a walk that reached no holding");
        assert!(matches!(super::group(&read(None, 3), &checked), Err(WitnessError::Malformed(_))));
    }

    #[test]
    fn a_held_or_queued_read_needs_the_entry_of_its_own_kind() {
        let reference = "held".to_owned();
        let (held_leaf, queued_leaf) = (held_deposit_key(&reference), withdrawal_queue_key(65));
        let value = B256::repeat_byte(1);
        let part = |leaf| Part::Leaf { key: leaf, value };
        // The witness gives the leaf at `leaf`, as a held deposit's entry when `held` and else as a queued one's.
        let given = |leaf: B256, held: bool| Checked {
            hashes: part(leaf).hashes(),
            leaves: BTreeMap::from([(leaf, value)]),
            closure: BTreeSet::new(),
            weights: [0; 2],
            holders_left_out: BTreeSet::new(),
            held: if held { BTreeSet::from([leaf]) } else { BTreeSet::new() },
            queued: if held { BTreeSet::new() } else { BTreeSet::from([leaf]) },
        };
        let keyed = |collection, key: String| Read { collection, mode: ReadMode::Key, key: Some(key), entries: 1 };
        let held = keyed("held_deposits", serde_json::to_string(&reference).expect("a reference encodes"));
        let queued = keyed("withdrawal_queue", "65".to_owned());
        let (held, queued) = (std::slice::from_ref(&held), std::slice::from_ref(&queued));
        let engine = Engine::new();
        assert_eq!(check(&engine, held, &given(held_leaf, true), &part(held_leaf)), Ok(()));
        let refused = check(&engine, held, &given(held_leaf, false), &part(held_leaf));
        assert_eq!(refused, Err(WitnessError::Omitted(held_leaf)));
        assert_eq!(check(&engine, queued, &given(queued_leaf, false), &part(queued_leaf)), Ok(()));
        let refused = check(&engine, queued, &given(queued_leaf, true), &part(queued_leaf));
        assert_eq!(refused, Err(WitnessError::Omitted(queued_leaf)));
    }

    #[test]
    fn a_held_read_needs_the_deposit_its_record_leaf_holds() {
        let reference = "held".to_owned();
        let record = held_record_key(&reference);
        let part = Part::Leaf { key: record, value: B256::repeat_byte(1) };
        let checked = Checked {
            hashes: part.hashes(),
            leaves: BTreeMap::new(),
            closure: BTreeSet::new(),
            weights: [0; 2],
            holders_left_out: BTreeSet::new(),
            held: BTreeSet::new(),
            queued: BTreeSet::new(),
        };
        let key = serde_json::to_string(&reference).expect("a reference encodes");
        let read = Read { collection: "held_deposits", mode: ReadMode::Key, key: Some(key), entries: 1 };
        let refused = check(&Engine::new(), std::slice::from_ref(&read), &checked, &part);
        assert_eq!(refused, Err(WitnessError::Omitted(record)));
    }

    #[test]
    fn a_custody_read_of_every_entry_needs_every_entry() {
        let mut engine = Engine::new();
        let iteration = |collection, key: Option<&str>, entries| Read {
            collection,
            mode: ReadMode::Iteration,
            key: key.map(str::to_owned),
            entries,
        };
        let incomplete = |collection: &str| Err(WitnessError::Incomplete(collection.to_owned()));
        let kind = |collection| collection_kind(collection).expect("a classed collection");
        let scan = iteration("deposits", None, 2);
        assert_eq!(custody_whole(&engine, kind("deposits"), &scan), Ok(()));
        engine.deposits.set_missing(1);
        engine.legacy_deposits.set_missing(1);
        engine.pending_deposits.set_missing(1);
        // Every read of the receipts or legacy credits other than by key reads them all. A walk's step does too.
        assert_eq!(custody_whole(&engine, kind("deposits"), &scan), incomplete("deposits"));
        let walked = iteration("deposits", Some("\"r\""), 1);
        assert_eq!(custody_whole(&engine, kind("deposits"), &walked), incomplete("deposits"));
        let legacy = iteration("legacy_deposits", None, 0);
        assert_eq!(custody_whole(&engine, kind("legacy_deposits"), &legacy), incomplete("legacy_deposits"));
        // A walk's step through the pending deposits identifies its entry, or covers none. A read of every one covers
        // each entry given.
        for step in [iteration("pending_deposits", Some("\"r\""), 1), iteration("pending_deposits", None, 0)] {
            assert_eq!(custody_whole(&engine, kind("pending_deposits"), &step), Ok(()));
        }
        let every = iteration("pending_deposits", None, 2);
        assert_eq!(custody_whole(&engine, kind("pending_deposits"), &every), incomplete("pending_deposits"));
        // A custody index commits no count. A seek's step passes, and a read that covers an entry but identifies none
        // fails.
        assert_eq!(
            custody_whole(&engine, kind("custody_above"), &iteration("custody_above", Some("\"r\""), 1)),
            Ok(())
        );
        let index = iteration("custody_above", None, 1);
        assert_eq!(custody_whole(&engine, kind("custody_above"), &index), incomplete("custody_above"));
    }
}
