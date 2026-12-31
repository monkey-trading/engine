use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::closeout::filled::tree::{account_key, key_account, least_after};
use crate::closeout::filled::*;

/// Accounts spread over the key space, and some sharing long prefixes, so trees have depth on both sides.
fn accounts(n: u8) -> Vec<AccountId> {
    (0..n)
        .map(|i| {
            let mut address = [i.wrapping_mul(37); 20];
            address[19] = i;
            if i % 3 == 0 {
                address[..4].copy_from_slice(&[0xab, 0xcd, 0xef, 0x01]);
            }
            AccountId(address)
        })
        .collect()
}

/// The whole set's tree written as a part with nothing off its paths.
fn full_part(members: &BTreeSet<AccountId>) -> Part {
    let mut part = Part::Empty;
    for account in members {
        part.write(&account_key(*account), Some(MEMBER)).expect("an empty part takes every write");
    }
    part
}

/// How many leading bits the keys of `a` and `b` share.
fn shared(a: AccountId, b: AccountId) -> u32 {
    let (a, b) = (account_key(a), account_key(b));
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| x ^ y)
        .position(|d| d != 0)
        .map_or(256, |byte| byte as u32 * 8 + (a[byte] ^ b[byte]).leading_zeros())
}

/// What reading `read` of `set` ends with: the payload of the panic, where it ends with one.
fn missing_of<T>(read: impl FnOnce() -> T) -> Option<Missing> {
    let caught = catch_unwind(AssertUnwindSafe(read)).err()?;
    caught.downcast_ref::<Missing>().copied()
}

#[test]
fn an_account_key_holds_its_address_first_and_names_it_back() {
    for account in accounts(20) {
        let key = account_key(account);
        assert_eq!(&key[..20], &account.0);
        assert_eq!(key_account(&key), Some(account));
    }
    let mut stray = account_key(accounts(1)[0]);
    stray[31] = 1;
    assert_eq!(key_account(&stray), None, "a key past an address names no account");
}

#[test]
fn the_engine_s_tree_and_a_witness_s_part_give_one_root_through_every_write() {
    let all = accounts(40);
    let mut whole = FilledSet::default();
    let mut given = FilledSet::given(Some(Part::Empty), FilledRoot::default());
    assert_eq!(whole.root(), FilledRoot { root: EMPTY, count: 0 });
    // Writes in a scattered order, an account noted twice kept once, and removals, each root taken as a unit ends.
    let order: Vec<AccountId> = all.iter().rev().step_by(3).chain(all.iter().step_by(2)).copied().collect();
    for (n, account) in order.iter().enumerate() {
        whole.insert(*account);
        given.insert(*account);
        if n % 7 == 3 {
            whole.remove(order[n / 2]);
            given.remove(order[n / 2]);
        }
        let root = whole.root();
        assert_eq!(given.root(), root, "after write {n}");
        assert!(root.well_formed());
        assert_eq!(root.root, full_part(whole.whole().expect("whole")).hash());
    }
    // A tree built over a set at once has the root its writes reached.
    let members = whole.whole().expect("whole").clone();
    assert_eq!(FilledSet::of(members.clone()).root(), whole.root());
    assert_eq!(whole.len(), members.len() as u64);
    // Every member taken out again leaves the empty tree's root.
    for account in &members {
        whole.remove(*account);
        given.remove(*account);
    }
    assert_eq!((whole.root(), given.root()), (FilledRoot::default(), FilledRoot::default()));
}

#[test]
fn the_next_account_from_a_part_on_the_cursor_s_and_its_successor_s_paths_is_the_set_s() {
    let all = accounts(60);
    let members: BTreeSet<AccountId> = all.iter().step_by(2).copied().collect();
    let mut whole = FilledSet::of(members.clone());
    let root = whole.root();
    let mut cursors: Vec<Option<AccountId>> = vec![None];
    cursors.extend(all.iter().map(|account| Some(*account)));
    for after in cursors {
        let next = whole.next_after(after);
        let expected = match after {
            Some(after) => members.range((std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded)).next(),
            None => members.first(),
        };
        assert_eq!(next.as_ref(), expected, "after {after:?}");
        // The part on the paths to the cursor and the account after it decides it, and is the set's.
        let part = whole.part(after.into_iter().chain(next)).expect("a root was taken");
        assert_eq!(part.hash(), root.root);
        let given = FilledSet::given(Some(part.clone()), root);
        assert_eq!(given.next_after(after), next, "from the part, after {after:?}");
        assert_eq!(
            least_after(&part, after.map(account_key).as_ref()).map(|key| key.and_then(|k| key_account(&k))),
            Ok(next)
        );
    }
}

#[test]
fn a_part_that_leaves_out_the_cursor_s_path_or_an_account_read_ends_the_step() {
    let all = accounts(60);
    let members: BTreeSet<AccountId> = all.iter().step_by(2).copied().collect();
    let mut whole = FilledSet::of(members.clone());
    let root = whole.root();
    let sorted: Vec<AccountId> = members.iter().copied().collect();
    // Where the cursor and the account before it part below where it parts from the account after it, the subtree off
    // the successor's path that holds the cursor holds two leaves: a part on the successor's path alone shows it
    // opaque, and the step cannot say what follows the cursor.
    let k = (1..sorted.len() - 1).find(|&k| shared(sorted[k - 1], sorted[k]) > shared(sorted[k], sorted[k + 1]));
    let k = k.expect("such a cursor");
    let (after, next) = (sorted[k], sorted[k + 1]);
    let part = whole.part([next]).expect("a root was taken");
    let given = FilledSet::given(Some(part), root);
    assert_eq!(missing_of(|| given.next_after(Some(after))), Some(Missing::Filled(after)));
    // Where the account after the cursor and the one after that part below where the cursor parts from it, a part on
    // the cursor's path alone shows what follows it opaque.
    let k = (0..sorted.len() - 2).find(|&k| shared(sorted[k + 1], sorted[k + 2]) > shared(sorted[k], sorted[k + 1]));
    let after = sorted[k.expect("such a cursor")];
    let part = whole.part([after]).expect("a root was taken");
    let given = FilledSet::given(Some(part), root);
    assert_eq!(missing_of(|| given.next_after(Some(after))), Some(Missing::Filled(after)));
    // An account whose path the part leaves out cannot be tested or noted.
    let outside = all[1];
    assert!(!members.contains(&outside));
    let part = whole.part([sorted[0]]).expect("a root was taken");
    let mut given = FilledSet::given(Some(part), root);
    assert_eq!(missing_of(|| given.contains(outside)), Some(Missing::Filled(outside)));
    assert_eq!(missing_of(AssertUnwindSafe(|| given.insert(outside))), Some(Missing::Filled(outside)));
    // A set given by its root alone answers nothing but its size and root.
    let mut bare = FilledSet::given(None, root);
    assert_eq!((bare.len(), bare.root()), (root.count, root));
    assert_eq!(missing_of(|| bare.contains(sorted[0])), Some(Missing::Filled(sorted[0])));
    assert_eq!(missing_of(|| bare.next_after(None)), Some(Missing::Filled(AccountId([0; 20]))));
}

#[test]
fn a_witness_s_part_notes_tests_and_removes_as_the_whole_set_does() {
    let all = accounts(30);
    let members: BTreeSet<AccountId> = all.iter().take(12).copied().collect();
    let mut whole = FilledSet::of(members.clone());
    let root = whole.root();
    let read: Vec<AccountId> = vec![all[3], all[20], all[25]];
    let mut given = FilledSet::given(whole.part(read.iter().copied()), root);
    for account in &read {
        assert_eq!(given.contains(*account), whole.contains(*account));
    }
    for (account, add) in [(all[20], true), (all[3], false), (all[25], true), (all[20], true)] {
        if add {
            whole.insert(account);
            given.insert(account);
        } else {
            whole.remove(account);
            given.remove(account);
        }
        assert_eq!(given.root(), whole.root());
    }
    // Emptied as a command begins, it stays a part, of the empty tree.
    given.clear();
    assert_eq!(given.root(), FilledRoot::default());
    given.insert(all[0]);
    assert_eq!(given.root(), FilledSet::of(BTreeSet::from([all[0]])).root());
}

#[test]
fn a_set_s_root_is_the_empty_tree_s_exactly_when_it_holds_none() {
    assert!(FilledRoot::default().well_formed());
    assert!(!FilledRoot { root: EMPTY, count: 1 }.well_formed());
    assert!(!FilledRoot { root: B256::with_last_byte(9), count: 0 }.well_formed());
    let mut one = FilledSet::of(BTreeSet::from([accounts(1)[0]]));
    assert!(one.root().well_formed());
}

#[test]
fn a_counted_unit_commits_the_counts_alone_and_builds_no_tree() {
    let mut filled = Filled::given(FilledSet::of(accounts(3).into_iter().collect()), FilledSet::default());
    let committed = filled.committed(crate::machine::Mode::Count);
    assert_eq!(committed.noted, FilledRoot { root: COUNTED, count: 3 });
    assert_eq!(committed.checking, FilledRoot::default());
    assert!(committed.noted.well_formed() && committed.checking.well_formed());
    for set in [&filled.noted, &filled.checking] {
        assert!(matches!(set, FilledSet::Whole { tree: None, .. }), "no tree built: {set:?}");
    }
    // Proving, the same sets commit their trees' roots.
    let proved = filled.committed(crate::machine::Mode::Prove);
    assert_eq!(proved.noted, FilledSet::of(accounts(3).into_iter().collect()).root());
    assert!(matches!(filled.noted, FilledSet::Whole { tree: Some(_), .. }));
}
