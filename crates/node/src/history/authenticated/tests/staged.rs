//! These tests check that only complete updates are published and that stages stay within their limits. They use
//! the real proof store on a file.

use super::*;

use crate::history::KINDS;
use crate::history::authenticated::model::PAYLOAD_CHUNK_BYTES;
use crate::history::authenticated::staging::{STAGED_BYTES, STAGED_KEYS};
use crate::history::authenticated::state::{STATE_KEY, State};

/// The number of events in a fanout command that fills several private stages. `FANOUT` is one and a half times
/// `STAGED_KEYS`, or 6,144 events. Four in five events belong to an account, and each writes about four keys.
/// `FANOUT` events therefore write about five stages of `STAGED_KEYS` keys.
const FANOUT: usize = STAGED_KEYS * 3 / 2;

/// Returns a command of `count` events that mixes accounts and kinds. Every fifth event identifies no account, so the
/// account events' cursor indices have gaps.
fn fanout(seq: u64, ts: Millis, count: usize) -> CommandEntry {
    let events = (0..count)
        .map(|index| match index % 5 {
            0 => deposit(A, 1),
            1 => deposit(B, 2),
            2 => Event::Financing { account: A, market: 1, amount: Fixed::from_int(-1) },
            3 => Event::BadDebt { account: B, amount: Fixed::from_int(1) },
            _ => Event::AdminApplied,
        })
        .collect();
    command(seq, ts, Some(events))
}

/// Returns the number of account events in a fanout of `count` events, which is the number the index queues.
fn fanout_accounts(count: usize) -> u64 {
    (0..count).filter(|index| index % 5 != 4).count() as u64
}

/// Returns a head at `root` that copies each field of `state` that a head also has. A head has no field for the
/// state's format or for its completeness marker, so the returned head leaves both out.
fn pending_candidate(root: &crate::authenticated::Root, state: &State) -> Head {
    Head {
        root: root.clone(),
        last_command: state.last_command,
        command_prefix: state.command_prefix,
        queue_lo: state.queue_lo,
        queue_hi: state.queue_hi,
        next_generation: state.next_generation,
        retention_ms: state.retention_ms,
    }
}

#[test]
fn a_fanout_command_uses_bounded_private_batches_and_publishes_only_complete_pages() {
    let (mut index, _) = fixture("fanout", 1_000);
    let entry = fanout(0, 0, FANOUT);
    let before = index.head();
    let mut commits = 0;
    index
        .ingest_observed(entry.clone(), |visible, root, info| {
            commits += 1;
            assert_eq!(visible.head(), before, "head() cannot acknowledge partial fanout");
            assert_eq!(
                visible.page(query(A)).expect("old public view"),
                Page { events: vec![], next: None, retained_from_ms: None }
            );
            assert!(info.keys <= STAGED_KEYS + 16);
            assert!(info.buffered_bytes <= STAGED_BYTES + 2 * PAYLOAD_CHUNK_BYTES);
            let bytes = visible.store.read(root, STATE_KEY)?.expect("private state");
            let state: State = serde_json::from_slice(&bytes)?;
            assert!(!state.complete);
            assert_eq!(state.command_prefix, prefix(std::slice::from_ref(&entry)));
            let candidate = pending_candidate(root, &state);
            let err = Index::resume(visible.store.clone(), candidate).err().expect("pending root refused");
            assert!(format!("{err:#}").contains("pending"));
            Ok(())
        })
        .expect("whole large command");
    assert!(commits >= 3, "{commits} private stages");
    assert_eq!(index.head().last_command, Some(CommandId::of(&entry).expect("identity")));
    assert_eq!(index.head().command_prefix, prefix(std::slice::from_ref(&entry)));
    assert_eq!(index.head().queue_hi, fanout_accounts(FANOUT));
    for account in [A, B, AccountId([0xee; 20])] {
        for kind in std::iter::once(None).chain(KINDS.iter().copied().map(Some)) {
            assert_all_pages(&index, std::slice::from_ref(&entry), account, kind, 50);
            assert_all_pages(&index, std::slice::from_ref(&entry), account, kind, 200);
        }
    }
}

/// A command's private stages commit without a sync, and its complete stage syncs them with itself. The whole
/// update costs one sync, however many stages it took.
#[test]
fn a_commands_private_stages_sync_once_with_its_complete_stage() {
    let (mut index, _) = fixture("stage-syncs", 1_000);
    let before = index.store.syncs();
    let mut stages = 0;
    index
        .ingest_observed(fanout(0, 0, FANOUT), |_, _, _| {
            stages += 1;
            Ok(())
        })
        .expect("whole large command");
    assert!(stages >= 3, "{stages} private stages");
    assert_eq!(index.store.syncs() - before, 1, "only the complete stage syncs");
}

/// The index writes its new nodes in the compact form, which is the `jmt` crate's borsh encoding of a node. The first
/// byte of that encoding is a node tag. Each value is well under one chunk. The index writes each value whole in its
/// leaf, with a first byte of 0. The command holds 40 events, and the 32 events that identify an account give the index
/// 32 event values. The test checks that more than 40 value rows start with 0. Those rows also include the index's
/// list, queue item and rank records and its state record.
#[test]
fn the_index_writes_its_nodes_compact_and_its_values_whole() {
    let (mut index, path) = fixture("compact-nodes", 1_000);
    index.ingest(fanout(0, 0, 40)).expect("a command");
    let root = index.head().root;
    let conn = rusqlite::Connection::open(&path).expect("the store");
    let version = i64::try_from(root.version.expect("a version")).expect("a version in range");
    let firsts = |table: &str, condition: &str| {
        let query = format!(
            "SELECT data FROM {table} WHERE space = (SELECT id FROM spaces WHERE namespace = ?1) AND version {condition} ?2"
        );
        let mut rows = conn.prepare(&query).expect("a query");
        rows.query_map((&root.namespace[..], version), |row| Ok(row.get::<_, Vec<u8>>(0)?[0]))
            .expect("rows")
            .collect::<rusqlite::Result<Vec<u8>>>()
            .expect("rows")
    };
    let nodes = firsts("nodes", "=");
    assert!(!nodes.is_empty() && nodes.iter().all(|tag| *tag <= 2), "{nodes:?}");
    // The update's values span its physical batches, and each batch is a version of its own.
    let values = firsts("value_rows", "<=");
    assert!(values.iter().filter(|tag| **tag == 0).count() > 40, "the 40 events' values are not whole: {values:?}");
}

#[test]
fn a_fanouts_expiry_on_no_events_keeps_equality_then_expires_every_row_and_kind() {
    let (mut index, _) = fixture("fanout-expiry", 100);
    let initial = fanout(0, 0, FANOUT);
    let equal = command(1, 100, None);
    let expired = command(2, 101, None);
    index.ingest(initial.clone()).expect("fanout");
    index.ingest(equal.clone()).expect("horizon equality on legacy-none command");
    for account in [A, B] {
        assert_all_pages(&index, &[initial.clone(), equal.clone()], account, None, 200);
    }
    let before = index.head();
    let mut commits = 0;
    index
        .ingest_observed(expired.clone(), |visible, _, info| {
            commits += 1;
            assert_eq!(visible.head(), before);
            assert!(info.keys <= STAGED_KEYS + 16);
            Ok(())
        })
        .expect("all exact expiry pieces");
    assert!(commits >= 3, "{commits} private stages");
    let queued = fanout_accounts(FANOUT);
    assert_eq!((index.head().queue_lo, index.head().queue_hi), (queued, queued));
    assert_eq!(index.head().command_prefix, prefix(&[initial, equal, expired]));
    for account in [A, B] {
        for kind in std::iter::once(None).chain(KINDS.iter().copied().map(Some)) {
            assert_eq!(
                index.page(PageQuery { kind: kind.map(str::to_owned), ..query(account) }).expect("empty"),
                Page { events: vec![], next: None, retained_from_ms: Some(1) }
            );
        }
    }
}

#[test]
fn midstage_append_failure_leaves_old_complete_head_pinned_and_refuses_any_stale_retry() {
    let (mut index, _) = fixture("midstage-append", 100);
    let original = command(0, 0, Some(vec![deposit(A, 7)]));
    index.ingest(original.clone()).expect("seed");
    let before = index.head();
    let entry = fanout(1, 1, FANOUT);
    let mut stages = 0;
    let mut failed_root = None;
    assert!(
        index
            .ingest_observed(entry.clone(), |visible, root, _| {
                stages += 1;
                assert_eq!(visible.head(), before);
                assert_eq!(visible.page(query(A))?, expected(std::slice::from_ref(&original), &query(A), 100));
                if stages == 3 {
                    failed_root = Some(root.clone());
                    anyhow::bail!("injected failure after three real private commits");
                }
                Ok(())
            })
            .is_err()
    );
    assert_eq!(stages, 3);
    assert_eq!(index.head(), before);
    assert!(index.requires_rebuild());
    assert!(index.ingest(entry).is_err());
    assert!(index.ingest(original.clone()).is_err(), "no retry acknowledgements from a failed generation");
    assert!(index.maintenance(crate::authenticated::COMPLETE_RECEIPT_BUDGET).is_err());
    let root = failed_root.expect("last acknowledged private root");
    let _ =
        index.store.gc(&root, crate::authenticated::COMPLETE_RECEIPT_BUDGET).expect("authenticated test maintenance");
    assert_eq!(index.page(query(A)).expect("old pin survives maintenance"), expected(&[original], &query(A), 100));
}

#[test]
fn mid_payload_failure_never_exposes_a_header_for_an_incomplete_event() {
    let (mut index, _) = fixture("mid-payload", 100);
    let before = index.head();
    let entry = command(0, 0, Some(vec![large_event(A, 6 * 1024 * 1024 + 31)]));
    let mut commits = 0;
    assert!(
        index
            .ingest_observed(entry.clone(), |visible, _, info| {
                commits += 1;
                assert_eq!(visible.head(), before);
                assert_eq!(visible.page(query(A))?, Page { events: vec![], next: None, retained_from_ms: None });
                assert!(info.buffered_bytes < 8 * 1024 * 1024);
                if commits == 2 {
                    anyhow::bail!("payload-stage failure");
                }
                Ok(())
            })
            .is_err()
    );
    assert_eq!(commits, 2);
    assert!(index.requires_rebuild());
    assert_eq!(index.head(), before);
    let mut fresh = Index::empty(index.store.clone(), [0x38; 32], 100).expect("fresh verified namespace");
    fresh.ingest(entry.clone()).expect("full verified rebuild");
    assert_eq!(fresh.page(query(A)).expect("complete large body"), expected(&[entry], &query(A), 100));
}

#[test]
fn pending_roots_and_stale_public_heads_never_become_recovery_authority() {
    let (mut index, _) = fixture("stale-public", 100);
    let first = command(0, 0, Some(vec![deposit(A, 1)]));
    index.ingest(first.clone()).expect("first");
    let mut old = Index::resume(index.store.clone(), index.head()).expect("retained complete reader");
    let second = command(1, 1, Some(vec![deposit(B, 2)]));
    index.ingest(second.clone()).expect("latest complete H");
    assert!(old.ingest(second).is_err(), "generic fork from an older C root is not supported");
    assert!(old.requires_rebuild());
    assert_eq!(old.page(query(A)).expect("old complete reads remain valid"), expected(&[first], &query(A), 100));
    assert_eq!(index.head().last_seq(), Some(1));
}
