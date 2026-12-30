use std::panic::{AssertUnwindSafe, catch_unwind};

use super::*;

/// A map holding positions 1 and 5 of the account `0x01…`, its leaves counting two more left out, with 2 proven absent.
fn partial() -> Held<u32, i64> {
    let mut held: Held<u32, i64> = [(1, 10), (5, 50)].into_iter().collect();
    held.set_left(Left {
        owner: AccountId([1; 20]),
        kind: EntryKind::Position,
        count: Some(2),
        absent: [2].into(),
        probe: None,
    });
    held
}

/// The payload a read ends with, or `None` when it reads what the witness gave.
fn ends(read: impl FnOnce(&mut Held<u32, i64>)) -> Option<Missing> {
    let mut held = partial();
    catch_unwind(AssertUnwindSafe(|| read(&mut held))).err().map(|payload| *payload.downcast().expect("a payload"))
}

#[test]
fn a_read_of_an_entry_left_out_ends_naming_it_and_a_read_of_one_given_or_proven_absent_does_not() {
    let entry = |key| Some(Missing::AccountEntry { account: AccountId([1; 20]), kind: EntryKind::Position, key });
    assert_eq!(ends(|held| assert_eq!(held.get(&1), Some(&10))), None);
    assert_eq!(ends(|held| assert_eq!(held.get(&2), None)), None, "proven absent");
    assert_eq!(
        ends(|held| {
            let _ = held.get(&3);
        }),
        entry(Some(3))
    );
    assert_eq!(
        ends(|held| {
            let _ = held.insert(3, 0);
        }),
        entry(Some(3))
    );
    assert_eq!(
        ends(|held| {
            let _ = held.remove(&4);
        }),
        entry(Some(4))
    );
    assert_eq!(
        ends(|held| {
            let _ = held.iter();
        }),
        entry(None)
    );
    assert_eq!(
        ends(|held| {
            let _ = held.keys();
        }),
        entry(None)
    );
    assert_eq!(ends(|held| assert_eq!(held.len(), 4)), None, "the leaves count those left out");
    assert_eq!(ends(|held| assert!(!held.is_empty())), None);
    // An entry taken away is then known absent, and one put at a key proven absent is held.
    assert_eq!(
        ends(|held| {
            assert_eq!(held.remove(&1), Some(10));
            assert_eq!(held.get(&1), None);
            assert_eq!(held.insert(2, 20), None);
            assert_eq!(held.get(&2), Some(&20));
            assert_eq!(held.len(), 4);
        }),
        None
    );
}

#[test]
fn a_map_with_nothing_left_out_reads_as_the_map_and_counts_unknown_end_a_count() {
    let mut whole: Held<u32, i64> = [(1, 10)].into_iter().collect();
    assert_eq!(whole.iter().count(), 1);
    assert_eq!(whole.get(&9), None);
    assert_eq!(whole.len(), 1);
    assert_eq!(serde_json::to_string(&whole).unwrap(), r#"{"1":10}"#, "it serializes as the entries it holds");
    let copy = whole.clone();
    whole.set_left(Left {
        owner: AccountId([1; 20]),
        kind: EntryKind::Levels,
        count: None,
        absent: BTreeSet::new(),
        probe: None,
    });
    let whole_read = Some(Missing::AccountEntry { account: AccountId([1; 20]), kind: EntryKind::Levels, key: None });
    let ends = |read: &dyn Fn()| catch_unwind(AssertUnwindSafe(read)).err().and_then(|p| p.downcast_ref().copied());
    assert_eq!(ends(&|| _ = whole.len()), whole_read, "no leaf counts the levels");
    // An encoding or comparison would take the entries given for all the account holds.
    assert_eq!(ends(&|| _ = serde_json::to_string(&whole)), whole_read, "an encoding");
    assert_eq!(ends(&|| _ = whole == copy), whole_read, "a comparison");
    assert_eq!(ends(&|| _ = copy == whole), whole_read, "a comparison either way");
}

#[test]
fn a_map_given_in_part_never_skips_its_encoding_even_with_none_given() {
    let mut none_given: Held<u32, i64> = Held::default();
    assert!(none_given.holds_none(), "an empty map the witness gave whole");
    none_given.set_left(Left {
        owner: AccountId([1; 20]),
        kind: EntryKind::Bet,
        count: Some(1),
        absent: [2].into(),
        probe: None,
    });
    assert!(!none_given.holds_none(), "an encoding reaches `Serialize`, which ends the step");
}

/// A trial gives the account whole: each read gives what the account holds, and each read that a witness giving it in
/// part would end on is recorded, a read by key whatever the map holds there.
#[test]
fn a_trial_reads_the_whole_map_and_records_each_read_a_witness_giving_it_in_part_would_end_on() {
    let owner = AccountId([1; 20]);
    let probe = Probe::default();
    let mut held: Held<u32, i64> = [(1, 10), (5, 50)].into_iter().collect();
    held.set_left(Left {
        owner,
        kind: EntryKind::Position,
        count: Some(0),
        absent: BTreeSet::new(),
        probe: Some(probe.clone()),
    });
    assert_eq!((held.get(&1), held.get(&3), held.len(), held.is_empty()), (Some(&10), None, 2, false));
    assert_eq!(
        probe.reads(),
        [(Some(owner), EntryKind::Position, Some(1)), (Some(owner), EntryKind::Position, Some(3))]
    );
    assert_eq!(held.iter().count(), 2);
    assert_eq!(serde_json::to_string(&held).unwrap(), r#"{"1":10,"5":50}"#, "a trial's encoding is the whole map's");
    assert!(probe.reads().contains(&(Some(owner), EntryKind::Position, None)), "a read of every entry");
    let mut levels: Held<u32, i64> = [(1, 10)].into_iter().collect();
    levels.set_left(Left {
        owner,
        kind: EntryKind::Levels,
        count: None,
        absent: BTreeSet::new(),
        probe: Some(probe.clone()),
    });
    assert!(!levels.is_empty(), "the whole map's answer");
    assert!(probe.reads().contains(&(Some(owner), EntryKind::Levels, None)), "no leaf counts the levels");
    let mut empty: Held<u32, i64> = Held::default();
    empty.set_left(Left { owner, kind: EntryKind::Bet, count: Some(0), absent: BTreeSet::new(), probe: Some(probe) });
    assert!(empty.holds_none(), "a trial's empty map is whole");
}
