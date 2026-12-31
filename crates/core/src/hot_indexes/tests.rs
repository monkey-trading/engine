//! Holder membership across recovery, and the rebuild's receipt coverage: the finalised base, whole
//! skipped spans, and the runs a span merges.

use super::*;
use crate::Fixed;
use crate::account::{EntryKind, LEFT_READS, Left, Position, Probe};
use crate::closeout::Site;
use crate::deposits::{CustodyCheckpoint, DepositBeneficiary, DepositReceipt, DepositStatus, RecordedDeposit};

use alloy_primitives::B256;
use std::cell::Cell;

#[test]
fn position_membership_tracks_open_flat_and_recovered_positions() {
    let (a, b) = (AccountId([1; 20]), AccountId([2; 20]));
    let mut engine = Engine::new();
    engine.ensure_hot_indexes();
    let position = Position { qty: Fixed::from_int(1), entry: Fixed::from_int(100) };
    engine.accounts.entry(a).or_default().positions.insert(1, position);
    engine.record_position(a, 1);
    engine.accounts.entry(b).or_default().positions.insert(2, position);
    engine.record_position(b, 2);
    assert_eq!(engine.hot_indexes.as_ref().unwrap().holders[&1], BTreeSet::from([a]));
    assert_eq!(engine.hot_indexes.as_ref().unwrap().holders[&2], BTreeSet::from([b]));
    engine.accounts.get_mut(&a).unwrap().positions.remove(&1);
    engine.record_position(a, 1);
    assert!(engine.hot_indexes.as_ref().unwrap().holders[&1].is_empty());

    let mut recovered: Engine = serde_json::from_slice(&serde_json::to_vec(&engine).unwrap()).unwrap();
    assert!(recovered.hot_indexes.is_none());
    recovered.ensure_hot_indexes();
    assert!(!recovered.hot_indexes.as_ref().unwrap().holders.contains_key(&1));
    assert_eq!(recovered.hot_indexes.as_ref().unwrap().holders[&2], BTreeSet::from([b]));
}

#[test]
fn rebuild_initialises_coverage_from_the_finalised_base() {
    // A restore whose first receipt sits just past a large finalised frontier rebuilds in
    // constant index work: every id below the base settled, so the span below it opens no
    // missing entries.
    let mut engine = Engine::new();
    engine.custody_checkpoint =
        Some(CustodyCheckpoint { block: 900, block_hash: B256::repeat_byte(9), deposit_count: 1_000_000 });
    let deposit = recorded(1_000_000, 1_000_000, DepositStatus::Finalised);
    engine.deposits.insert(deposit.receipt.reference(), deposit);
    engine.ensure_hot_indexes();
    let coverage = &engine.hot_indexes.as_ref().unwrap().coverage;
    assert!(coverage.missing.is_empty(), "the settled span below the base stays covered");
    assert_eq!(coverage.totals.hwm, 1_000_001);
    assert_eq!(coverage.run_insertions, 0, "no id below the base was walked");
}

#[test]
fn rebuild_inserts_a_large_skipped_interval_as_one_run() {
    // With no finalised frontier, a receipt far above the first opens the whole skipped
    // interval as a single merged run, not one entry per settled id.
    let mut engine = Engine::new();
    for deposit in [recorded(0, 1000, DepositStatus::Finalised), recorded(100_000, 101_000, DepositStatus::Finalised)] {
        engine.deposits.insert(deposit.receipt.reference(), deposit);
    }
    engine.ensure_hot_indexes();
    let coverage = &engine.hot_indexes.as_ref().unwrap().coverage;
    assert_eq!(*coverage.missing, BTreeMap::from([(1, 99_999)]), "one run for the whole interval");
    assert_eq!(coverage.run_insertions, 1);
}

#[test]
fn a_skipped_span_merges_a_reversal_run_it_passes_over() {
    // A reversed id above every live id raises the high-water mark past it, the ids it passes
    // over joining its run, as a credit there raised it; a later receipt's skipped span merges
    // with that run instead of overlapping it, so the runs stay disjoint and no id is named twice.
    let mut engine = Engine::new();
    for deposit in [recorded(3, 1003, DepositStatus::Finalised), recorded(7, 1007, DepositStatus::Reversed)] {
        engine.deposits.insert(deposit.receipt.reference(), deposit);
    }
    engine.ensure_hot_indexes();
    let mut coverage = engine.hot_indexes.take().unwrap().coverage;
    assert_eq!(*coverage.missing, BTreeMap::from([(0, 2), (4, 7)]));
    assert_eq!(coverage.totals.hwm, 8);
    coverage.add_above_frontier("0xfeed:9".into(), 20, Fixed::from_int(1), 2);
    assert_eq!(*coverage.missing, BTreeMap::from([(0, 2), (4, 19)]));
}

/// A recorded house receipt at vault deposit id `id`, observed at `block`.
fn recorded(id: u64, block: u64, status: DepositStatus) -> RecordedDeposit {
    let mut hash = [0u8; 32];
    hash[..8].copy_from_slice(&id.to_be_bytes());
    RecordedDeposit {
        receipt: DepositReceipt {
            block,
            block_hash: B256::from(hash),
            tx_hash: B256::repeat_byte(0x40),
            log_index: 0,
            transaction_deposit_index: 0,
            deposit_id: id,
            beneficiary: DepositBeneficiary::House,
            amount: Fixed::from_int(1),
            event: None,
        },
        status,
        updated_at_seq: 1,
        uncredited: None,
        payer: None,
    }
}

#[test]
fn a_level_index_built_once_read_holds_a_change_to_levels_made_while_unbuilt() {
    use crate::common::BTC;
    use crate::common::levels::{funded, levels, open_with};
    use crate::types::Side;
    let (mut h, client, _) = funded();
    open_with(&mut h, &client, BTC, Side::Buy, "0.5", "100000", levels(Some("110000"), Some("90000")));
    let decoded = || -> Engine { serde_json::from_slice(&serde_json::to_vec(&h.engine).unwrap()).unwrap() };
    let (mut kept, mut lazy) = (decoded(), decoded());
    kept.ensure_hot_indexes();
    lazy.build_indexes_but_levels();
    assert!(kept.level_index_built() && !lazy.level_index_built());
    let index = |engine: &Engine| format!("{:?}", engine.hot_indexes.as_ref().expect("built").levels);
    let unbuilt = index(&lazy);
    // A change to the account's levels while the index is unbuilt keys nothing, and a rebuild after it holds what the
    // kept index's upkeep made of it.
    for engine in [&mut kept, &mut lazy] {
        let account = engine.accounts.get_mut(&client.account).expect("funded");
        account.levels.get_mut(&BTC).expect("levels set").stop_loss = Some(Fixed::from_int(95_000));
        engine.record_levels(client.account, BTC);
    }
    assert!(!lazy.level_index_built(), "upkeep of an unbuilt index builds nothing");
    assert_eq!(index(&lazy), unbuilt, "upkeep of an unbuilt index writes no entry into it");
    lazy.ensure_level_index();
    assert_eq!(index(&lazy), index(&kept));
    lazy.assert_level_keys_current();
}

/// A walk of every holder reads the holders index and the set of accounts whose positions a witness left out. It asks
/// no account what a witness left out of it. The walk therefore touches only the holders it returns, at 2,000 accounts
/// as at 1,000.
#[test]
fn a_walk_of_every_holder_asks_no_account_whether_a_witness_gave_it_in_part() {
    let walk = |accounts: u32| {
        let mut engine = Engine::new();
        let position = Position { qty: Fixed::from_int(1), entry: Fixed::from_int(100) };
        for index in 0..accounts {
            let acct = engine.accounts.entry(numbered(index)).or_default();
            // The first account of each tenth of the range holds a position, so ten holders are spread through the
            // account order.
            if index % (accounts / 10) == 0 {
                acct.positions.insert(1, position);
            }
        }
        engine.ensure_hot_indexes();
        LEFT_READS.with(|reads| reads.set(0));
        let (mut holders, mut after) = (0, None);
        while let Some(account) = engine.next_holder(&Site::All, after) {
            (holders, after) = (holders + 1, Some(account));
        }
        (holders, LEFT_READS.with(Cell::get))
    };
    assert_eq!(walk(1_000), (10, 0), "the holders walked, and the accounts asked what a witness left out");
    assert_eq!(walk(2_000), (10, 0));
}

/// A walk of every holder visits an account whose positions a witness left out, between two holders given whole,
/// before and after the indexes are rebuilt. It never visits an account that only a builder's trial marked, whose map
/// holds every entry.
#[test]
fn a_walk_of_every_holder_visits_an_account_whose_positions_a_witness_left_out() {
    let (holder, left_out, trial, last) = (numbered(1), numbered(2), numbered(3), numbered(4));
    let mut engine = Engine::new();
    let position = Position { qty: Fixed::from_int(1), entry: Fixed::from_int(100) };
    for account in [holder, last] {
        engine.accounts.entry(account).or_default().positions.insert(1, position);
    }
    let left = |owner, count, probe| Left { owner, kind: EntryKind::Position, count, absent: BTreeSet::new(), probe };
    engine.accounts.entry(left_out).or_default().positions.set_left(left(left_out, Some(1), None));
    engine.accounts.entry(trial).or_default().positions.set_left(left(trial, Some(0), Some(Probe::default())));
    for rebuilt in [false, true] {
        if rebuilt {
            engine.hot_indexes = None;
        }
        engine.ensure_hot_indexes();
        assert_eq!(engine.next_holder(&Site::All, Some(holder)), Some(left_out), "rebuilt: {rebuilt}");
        assert_eq!(engine.next_holder(&Site::All, Some(left_out)), Some(last), "rebuilt: {rebuilt}");
    }
}

/// Returns the account whose address starts with `index`.
fn numbered(index: u32) -> AccountId {
    let mut id = [0; 20];
    id[..4].copy_from_slice(&index.to_be_bytes());
    AccountId(id)
}
