//! These tests run the authenticated index against a real packed `Store` on disk.

use std::fs;
use std::path::{Path, PathBuf};

use engine_core::Fixed;
use engine_core::command::{Command, Sequenced};
use engine_core::event::Event;
use engine_core::types::{AccountId, Millis};
use serde::Serialize;

use crate::authenticated::Store;
use crate::history::authenticated::blobs::read_event;
use crate::history::authenticated::model::{ListId, Metadata, Position, Row, Stored, event_kind};
use crate::history::authenticated::staging::STAGED_KEYS;
use crate::history::authenticated::state::CommandId;
use crate::history::authenticated::{Head, Index};
use crate::history::{HistoryEvent, Page, PageQuery, account_of};
use crate::log::{CommandEntry, Offset, command_digest, extend_command_prefix};
use crate::test_support::scratch_dir;

mod api;
mod batch;
mod bench;
mod derived;
mod faults;
mod maintenance;
mod payloads;
mod physical;
mod retention;
mod staged;
mod stored;

const A: AccountId = AccountId([0xa; 20]);
const B: AccountId = AccountId([0xb; 20]);
const NAMESPACE: [u8; 32] = [0x37; 32];
/// The number of one account's events that fill a stage and spill into the next. Each event writes four keys, and
/// a stage commits at `STAGED_KEYS` keys.
const PAST_A_STAGE: usize = STAGED_KEYS / 2;

/// Reopens the packed `Store` at `path` read-only. Opening it does not build a root from what is on disk. The function
/// panics when the store cannot be opened.
fn open_store(path: &Path) -> Store {
    Store::open_existing(path).expect("open actual packed authenticated store")
}

/// Returns an empty index in a new store of the test's own, and the store's path. No namespace or mutable global state
/// is shared with other tests. The function panics when the directory, the store or the empty index cannot be created.
fn fixture(name: &str, retention_ms: Millis) -> (Index, PathBuf) {
    let dir = scratch_dir(&format!("history-auth-{name}"));
    fs::create_dir_all(&dir).expect("private test directory");
    let path = dir.join("authenticated.sqlite");
    let store = Store::create(&path).expect("create actual packed authenticated store");
    (Index::empty(store, NAMESPACE, retention_ms).expect("empty index"), path)
}

/// Returns a command at `seq` timestamped `ts` with `events`, as the index receives it once its input is verified.
fn command(seq: u64, ts: Millis, events: Option<Vec<Event>>) -> CommandEntry {
    CommandEntry { seal: None, sequenced: Sequenced { seq, ts, cmd: Command::Tick }, events }
}

/// Returns a small deposit event for `account` whose amount, `n`, tells it apart.
fn deposit(account: AccountId, n: i64) -> Event {
    Event::Deposited { account, amount: Fixed::from_int(n) }
}

/// Returns a query for `account` at the API's largest page size. A test can add cursors or a kind filter.
fn query(account: AccountId) -> PageQuery {
    PageQuery { account, kind: None, before: None, after: None, limit: 200 }
}

/// Returns the page that `query` should give, worked out from the original commands without the index. The cursors
/// carry each event's original index in its command. The function panics when:
///
/// - an event cannot be serialized;
/// - an event's JSON has no `type` string;
/// - an event's index in its command does not fit a `u32`.
fn expected(commands: &[CommandEntry], query: &PageQuery, retention_ms: Millis) -> Page {
    let horizon = commands.last().map_or(i64::MIN, |last| last.sequenced.ts.saturating_sub(retention_ms));
    let mut events: Vec<HistoryEvent> = commands
        .iter()
        .flat_map(|command| {
            command.events.iter().flatten().enumerate().filter_map(move |(index, event)| {
                let cursor = Offset { seq: command.sequenced.seq, index: u32::try_from(index).expect("fixture index") };
                let kind =
                    serde_json::to_value(event).expect("fixture event")["type"].as_str().expect("kind").to_owned();
                (account_of(event) == Some(query.account)
                    && command.sequenced.ts >= horizon
                    && query.kind.as_ref().is_none_or(|wanted| *wanted == kind)
                    && query.before.is_none_or(|before| cursor < before)
                    && query.after.is_none_or(|after| cursor > after))
                .then(|| HistoryEvent { cursor, ts: command.sequenced.ts, event: event.clone() })
            })
        })
        .collect();
    events.reverse();
    let next = if events.len() > query.limit {
        events.truncate(query.limit);
        events.last().map(|event| event.cursor)
    } else {
        None
    };
    let retained_from_ms = commands.last().map(|last| last.sequenced.ts.saturating_sub(retention_ms));
    Page { events, next, retained_from_ms }
}

/// Returns a list's metadata, proved and decoded through the real `Store`. The function panics when:
///
/// - the read or its proof fails;
/// - the list is absent;
/// - the metadata does not decode.
fn meta(index: &Index, account: AccountId, kind: Option<u8>) -> Metadata {
    let bytes = index
        .store
        .read(&index.head.root, &ListId { account, kind }.key())
        .expect("proved metadata")
        .expect("fixture populated list");
    Metadata::decode(&bytes).expect("fixture metadata")
}

/// Returns the header at `position`, proved and decoded through the real `Store`. The function panics when:
///
/// - the read or its proof fails;
/// - the rank is absent;
/// - the header does not decode.
fn stored_row(index: &Index, position: Position) -> Row {
    let bytes = index.store.read(&index.head.root, &position.key()).expect("proved rank").expect("fixture rank");
    Row::decode(&bytes).expect("fixture row")
}

/// Returns `value` encoded as an event's payload is stored. A test uses it to inject a semantic fault without
/// forging proof bytes. The function panics when `value` cannot be serialized.
fn encoded<T: Serialize>(value: &T) -> Option<Vec<u8>> {
    Some(serde_json::to_vec(value).expect("encode fixture mutation"))
}

/// Returns a list or queue header encoded as it is stored, for injecting a semantic fault.
fn stored<T: Stored>(value: &T) -> Option<Vec<u8>> {
    Some(value.encode())
}

/// Commits `changes` to a new root and moves the index's head to it. The root is valid in the tree but inconsistent in
/// meaning, so a test exercises the index's semantic checks rather than its proofs. The function panics when the commit
/// or the lease on the new root fails.
fn rewrite(index: &mut Index, changes: Vec<(Vec<u8>, Option<Vec<u8>>)>) {
    let root = index.store.update(&index.head.root, changes).expect("construct fixture fault root");
    index._visible_pin = index.store.lease(&root).expect("pin fixture fault root");
    index.head.root = root;
}

/// Returns an index that holds six deposits of one account, each in a command of its own. Each rank is therefore known
/// to a test that injects a fault. The function panics when the fixture cannot be created. It also panics when a
/// command cannot be indexed.
fn ranked_fixture(name: &str) -> (Index, PathBuf) {
    let (mut index, path) = fixture(name, 1_000);
    for seq in 0..6 {
        index
            .ingest(command(seq, i64::try_from(seq).expect("fixture time"), Some(vec![deposit(A, 1)])))
            .expect("ingest fixture");
    }
    (index, path)
}

/// Rewrites or deletes the payload `original` in the `Store`'s `value_rows` table. The index stores each such
/// payload whole, after a 0 byte (`stored_whole`).
///
/// The function writes through a separate connection, as the host could. The connection only injects faults, and
/// the index never trusts it. The function panics when the connection or the SQL statement fails. It also panics when
/// no stored value matches `original`.
fn tamper_payload(path: &Path, original: &[u8], replacement: Option<&[u8]>) {
    let conn = rusqlite::Connection::open(path).expect("host connection to private fixture");
    let original = stored_whole(original);
    let changed = match replacement {
        Some(bytes) => conn.execute(
            "UPDATE value_rows SET data = ?1 WHERE data = ?2",
            rusqlite::params![stored_whole(bytes), original],
        ),
        None => conn.execute("DELETE FROM value_rows WHERE data = ?1", [original]),
    }
    .expect("inject packed payload fault");
    assert!(changed > 0, "fault must alter actual packed payload bytes");
}

/// Returns a value of at most one chunk as the index stores it, whole in its leaf.
fn stored_whole(value: &[u8]) -> Vec<u8> {
    [&[0u8][..], value].concat()
}

/// Opens the store at `path` and enables writes, standing in for the preflight that authorizes writes. The function
/// panics when the store cannot be opened. It also panics when the store's writes cannot be enabled.
fn open_writer(path: &Path) -> Store {
    let store = open_store(path);
    store.enable_writes().expect("authorize fixture writes after preflight");
    store
}

/// Returns the command prefix of `commands`, computed without the index by the log's own functions. The function panics
/// when a command's digest cannot be computed.
fn prefix(commands: &[CommandEntry]) -> [u8; 32] {
    commands.iter().fold([0; 32], |previous, command| {
        extend_command_prefix(previous, command_digest(command).expect("fixture command identity"))
    })
}

/// Returns the event that `row` locates, read under the index's trusted head root. The function panics when
/// `read_event` fails.
fn stored_event(index: &Index, row: &Row) -> Event {
    read_event(&index.store, &index.head.root, row).expect("proved complete fixture event")
}

/// Checks every page of the account's history, and all the pages together, against the pages worked out from the
/// original commands. The function panics when:
///
/// - `expected` panics;
/// - a page cannot be read;
/// - a page differs from the page worked out from the commands;
/// - the pages together differ from every event worked out from the commands;
/// - pagination needs more pages than the number of events plus one.
fn assert_all_pages(index: &Index, commands: &[CommandEntry], account: AccountId, kind: Option<&str>, limit: usize) {
    let mut request = PageQuery { account, kind: kind.map(str::to_owned), limit: usize::MAX, ..query(account) };
    let all = expected(commands, &request, index.head().retention_ms).events;
    request.limit = limit;
    let mut actual = Vec::new();
    let mut pages = 0;
    loop {
        pages += 1;
        assert!(pages <= all.len() + 1, "pagination must make strict progress");
        let want = expected(commands, &request, index.head().retention_ms);
        let page = index
            .page(PageQuery {
                account,
                kind: request.kind.clone(),
                before: request.before,
                after: request.after,
                limit,
            })
            .expect("proved complete page");
        assert_eq!(page, want);
        request.before = page.next;
        actual.extend(page.events);
        if request.before.is_none() {
            break;
        }
    }
    assert_eq!(actual, all);
}

/// Returns a valid account event whose `chain_ref` is about `bytes` long. A large event crosses the store's value
/// limits and the staging limits.
fn large_event(account: AccountId, bytes: usize) -> Event {
    Event::DepositRejected {
        account,
        amount: Fixed::from_int(1),
        chain_ref: format!("begin-{}-end", "x".repeat(bytes)),
        reason: engine_core::event::Reject::DuplicateReference,
    }
}

mod generation_lifecycle;
