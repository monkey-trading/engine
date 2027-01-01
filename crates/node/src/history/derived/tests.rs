use engine_core::Fixed;
use engine_core::binary::{BinaryListed, BinarySettled, ExpiryKind};
use engine_core::command::{Command, Sequenced};
use engine_core::financing::ChargesTree;
use engine_core::types::AccountId;

use super::*;

#[test]
fn a_commands_rows_must_be_the_ones_its_aggregates_cover() {
    let events = [aggregate(2), Event::AdminApplied, aggregate(1)];
    let derived = Derived::of(7, &events, rows(3).into()).unwrap().expect("rows");
    let at = |aggregate: &Aggregate| (aggregate.index, aggregate.first, aggregate.positions);
    assert_eq!(derived.aggregates.iter().map(at).collect::<Vec<_>>(), [(0, 0, 2), (2, 2, 1)]);
    assert_eq!(derived.rows_of(&derived.aggregates[1]), &rows(3)[2..]);
    for (events, rows) in [(vec![aggregate(2)], rows(3)), (vec![aggregate(2)], rows(1)), (Vec::new(), rows(1))] {
        assert!(Derived::of(7, &events, rows.into()).is_err(), "rows the aggregates do not cover are refused");
    }
    let nothing = DerivedOutput::default();
    assert!(Derived::of(7, &[Event::AdminApplied], nothing).unwrap().is_none(), "no rows, nothing kept");
}

#[test]
fn the_newest_commands_rows_are_kept_and_each_rollovers_tree_proves_its_rows() {
    let mut kept = DerivedRows::default();
    let seqs: Vec<u64> = (0..=RETAINED as u64).map(|n| 3 + 3 * n).collect();
    for &seq in &seqs {
        kept.keep(seq, Derived::of(seq, &[aggregate(4)], rows(4).into()).unwrap().expect("rows"));
    }
    assert!(kept.get(seqs[0]).is_none(), "the oldest past {RETAINED} goes");
    assert!(kept.get(seqs[1]).is_some(), "the next is kept");
    let derived = kept.get(seqs[RETAINED]).expect("the newest is kept");
    assert_eq!(derived.rows.financing.len(), 4);
    let [tree] = derived.trees() else { panic!("one rollover's tree") };
    let proof = tree.proof(&derived.rows.financing, account(2)).expect("a charged account");
    assert!(proof.verify(ChargesTree::new(&rows(4)).root()));
    assert_eq!(proof.charges.len(), 2, "both of the account's charges");
    assert!(std::ptr::eq(derived.trees(), derived.trees()), "the trees are built once");
}

#[test]
fn a_deriver_takes_kept_rows_and_none_for_a_command_that_derives_none() {
    let (sender, receiver) = watch::channel(DerivedRows::default());
    let mut deriver = Deriver::new(receiver, None);
    assert_eq!(deriver.rows(&command(5, vec![Event::AdminApplied])).unwrap(), None);
    let rollover = command(6, vec![aggregate(4)]);
    let err = deriver.rows(&rollover).expect_err("no rows kept and no log to replay");
    assert!(format!("{err:#}").contains("no rows kept for seq 6"), "{err:#}");
    sender.send_modify(|kept| kept.keep(6, Derived::of(6, &[aggregate(4)], rows(4).into()).unwrap().expect("rows")));
    assert_eq!(deriver.rows(&rollover).unwrap().as_deref(), Some(&rows(4).into()));
    let short = command(6, vec![aggregate(3)]);
    assert!(deriver.rows(&short).is_err(), "kept rows other than the aggregates cover are refused");
}

#[tokio::test]
async fn the_legacy_index_stores_derived_rows_after_the_logged_events() {
    let path = crate::test_support::scratch_dir("derived-legacy").join(crate::history::INDEX_FILE);
    let retention = crate::test_support::RETENTION.as_millis() as i64;
    let mut writer = crate::history::store::Writer::open(&path, retention).unwrap().0;
    let logged = command(6, vec![aggregate(4), Event::Deposited { account: account(2), amount: Fixed::ONE }]);
    writer.write_derived(&[(&logged, Some(Arc::new(rows(4).into())))]).unwrap();
    let reader = crate::history::Reader::new(path, watch::channel(true).1);
    let query = |kind: Option<&str>| crate::history::PageQuery {
        account: account(2),
        kind: kind.map(str::to_owned),
        before: None,
        after: None,
        limit: 10,
    };
    let page = reader.page(query(Some("financing"))).await.unwrap().expect("ready");
    let cursors: Vec<String> = page.events.iter().map(|event| event.cursor.to_string()).collect();
    assert_eq!(cursors, ["6:4", "6:3"], "account 2's two rows, past the two logged events");
    assert_eq!(page.events[1].event, rows(4)[1].event(), "the event the row stands for");
    let all = reader.page(query(None)).await.unwrap().expect("ready");
    assert_eq!(all.events.len(), 3, "the deposit and the rows");
}

#[test]
fn stored_rows_are_taken_only_once_they_give_the_logged_aggregates() {
    let store = RowsStore::new(&crate::test_support::scratch_dir("derived-store"), 1_000);
    let rows = rows(4);
    let logged = command(6, vec![rooted(&rows)]);
    assert!(store.derived(&logged).unwrap().is_none(), "no file");
    store.record(6, 0, &rows.clone().into()).unwrap();
    assert_eq!(store.derived(&logged).unwrap().expect("stored").rows.financing, rows);
    let mut changed = rows.clone();
    changed[1].amount = Fixed::ONE;
    store.record(6, 0, &changed.into()).unwrap();
    assert!(store.derived(&logged).is_err(), "rows the host changed miss the logged root");
    store.record(6, 5, &rows.clone().into()).unwrap();
    assert!(store.derived(&logged).is_err(), "another command's rows");
    store.record(6, 0, &rows[..3].to_vec().into()).unwrap();
    assert!(store.derived(&logged).is_err(), "another count of rows");
    assert!(store.derived(&command(7, vec![Event::AdminApplied])).unwrap().is_none(), "a command with no rows");
}

#[test]
fn the_store_keeps_rows_for_the_retention_and_drops_what_a_crash_or_the_host_left() {
    let dir = crate::test_support::scratch_dir("derived-store-prune");
    let (store, financing) = (RowsStore::new(&dir, 1_000), dir.join("financing"));
    let both = DerivedOutput { financing: rows(2), binary_payouts: payouts(5, 2) };
    store.record(1, 0, &both).unwrap();
    let left = [("7.partial", &b"crash"[..]), ("8.rows", b"not rows"), ("8.payouts", b"no"), ("notes.txt", b"other")];
    for (name, bytes) in left {
        std::fs::write(financing.join(name), bytes).unwrap();
    }
    store.record(2, 1_000, &rows(2).into()).unwrap();
    assert!(financing.join("1.rows").exists() && financing.join("1.payouts").exists(), "within the retention");
    assert!(!financing.join("7.partial").exists() && !financing.join("8.rows").exists());
    assert!(!financing.join("8.payouts").exists());
    store.record(3, 1_001, &rows(2).into()).unwrap();
    assert!(!financing.join("1.rows").exists() && !financing.join("1.payouts").exists(), "past the retention");
    assert!(financing.join("2.rows").exists() && financing.join("notes.txt").exists());
}

#[test]
fn a_commands_payout_rows_are_the_ones_its_settlements_cover_after_its_financing_rows() {
    let (yes, no) = (payouts(7, 3), payouts(8, 2));
    let events = [rooted(&rows(2)), settled(7, &yes), Event::AdminApplied, settled(8, &no), settled(9, &[])];
    let output = DerivedOutput { financing: rows(2), binary_payouts: [yes.clone(), no.clone()].concat() };
    let derived = Derived::checked(7, &events, output.clone()).unwrap().expect("rows");
    let at = |settlement: &Settlement| (settlement.index, settlement.market, settlement.first, settlement.holders);
    assert_eq!(derived.settlements.iter().map(at).collect::<Vec<_>>(), [(1, 7, 0, 3), (3, 8, 3, 2), (4, 9, 5, 0)]);
    assert_eq!(derived.payouts_of(&derived.settlements[1]), no.as_slice());
    let [first, second, none] = derived.payout_trees() else { panic!("a tree a strike") };
    let proof = second.proof(&no, no[1].account).expect("a holder");
    assert!(proof.verify(derived.settlements[1].root) && first.proof(&yes, yes[2].account).is_some());
    assert!(second.proof(&no, yes[2].account).is_none(), "an account that held only the first strike");
    assert_eq!(none.root(), B256::ZERO);
    let short = DerivedOutput { binary_payouts: yes.clone(), ..output.clone() };
    assert!(Derived::of(7, &events, short).is_err(), "rows the settlements do not cover are refused");
    let mut altered = output.clone();
    altered.binary_payouts[0].payout = Fixed::ZERO;
    assert!(Derived::of(7, &events, altered.clone()).is_ok() && Derived::checked(7, &events, altered).is_err());
    // The history lists the financing rows and then the payout rows, after the logged events.
    let command = command(7, events.to_vec());
    let listed: Vec<Event> = indexed(&command, Some(&Arc::new(output.clone()))).map(Cow::into_owned).collect();
    let financing = output.financing.iter().map(FinancingRow::event);
    let rows: Vec<Event> = financing.chain(output.binary_payouts.iter().map(BinaryPayoutRow::event)).collect();
    assert_eq!(listed[..events.len()], events);
    assert_eq!(listed[events.len()..], rows);
}

#[test]
fn stored_payouts_are_taken_only_once_they_give_the_logged_roots_and_both_files_are_there() {
    let dir = crate::test_support::scratch_dir("derived-store-payouts");
    let store = RowsStore::new(&dir, 1_000);
    let (charges, paid) = (rows(2), payouts(7, 3));
    let logged = command(6, vec![rooted(&charges), settled(7, &paid)]);
    let output = DerivedOutput { financing: charges.clone(), binary_payouts: paid.clone() };
    store.record(6, 0, &output).unwrap();
    assert!(store.holds(6, 0, &output));
    assert_eq!(*store.derived(&logged).unwrap().expect("stored").rows, output);
    let mut changed = output.clone();
    changed.binary_payouts[2].qty = -changed.binary_payouts[2].qty;
    store.record(6, 0, &changed).unwrap();
    assert!(store.derived(&logged).is_err(), "payouts the host changed miss the logged root");
    std::fs::remove_file(dir.join("financing/6.payouts")).unwrap();
    store.record(6, 0, &charges.into()).unwrap();
    assert!(store.derived(&logged).unwrap().is_none(), "the payouts' file is missing");
    let alone = command(8, vec![settled(7, &paid)]);
    store.record(8, 0, &DerivedOutput { financing: Vec::new(), binary_payouts: paid.clone() }).unwrap();
    assert_eq!(store.derived(&alone).unwrap().expect("stored").rows.binary_payouts, paid);
}

#[test]
fn an_empty_store_reads_the_log_from_the_newest_snapshot_before_the_retention() {
    let (log, snapshots, history) = dirs("terms-recovery");
    // Strike 7 is listed on day 4. The snapshot on day 7 holds no live strike, so the strike has settled by then.
    // The history keeps three days, so on day 9 the rows of the strike's settlement on day 6 are still served.
    // Strike 6, listed at genesis and not live on day 3, is read only by a start from genesis.
    let entries = logged_days(&log, &[(0, 6), (4, 7)], 10, 100);
    crate::daily_snapshots::publish_activated(&snapshots, 3, 3 * DAY);
    crate::daily_snapshots::publish_activated(&snapshots, 7, 7 * DAY);
    // The store held the strike until the host deleted its file.
    let terms = BinaryTerms::open(&history, 3 * DAY, &[7; 32]);
    for entry in &entries[..9] {
        terms.fold(entry.sequenced.seq, entry.events.as_deref().unwrap());
    }
    drop(terms);
    std::fs::remove_file(history.join("binaries.jsonl")).unwrap();

    let terms = Arc::new(BinaryTerms::open(&history, 3 * DAY, &[7; 32]));
    assert_eq!((terms.through(), terms.get(7)), (None, None));
    deriving(log, snapshots, terms.clone()).rows(&entries[9]).unwrap();
    assert_eq!(terms.get(7).and_then(|question| question.listed), Some(Offset { seq: 4, index: 0 }), "from day 3's");
    assert!(terms.get(6).is_none(), "the log is read from day 3's snapshot, not from genesis");
    assert_eq!(terms.through(), Some(9));
}

#[test]
fn an_empty_store_on_a_trimmed_log_starts_at_the_oldest_snapshot_it_can_read_after() {
    let (log, snapshots, history) = dirs("terms-recovery-trimmed");
    // No snapshot is from before the oldest row served on day 9. The host no longer holds the log's first segment.
    // Strike 5, listed at seq 7 and not live at day 7's snapshot, is read only by a start before that snapshot.
    let entries = logged_days(&log, &[(7, 5), (8, 7)], 10, 2);
    crate::daily_snapshots::publish_activated(&snapshots, 7, 7 * DAY);
    crate::daily_snapshots::publish_activated(&snapshots, 8, 8 * DAY);
    let first = std::fs::read_dir(&log).unwrap().map(|entry| entry.unwrap().path());
    let first =
        first.filter(|path| path.file_name().and_then(|name| crate::log::segment_seq(name.to_str()?)) == Some(0));
    std::fs::remove_file(first.last().expect("the first segment")).unwrap();

    let terms = Arc::new(BinaryTerms::open(&history, 3 * DAY, &[7; 32]));
    deriving(log, snapshots, terms.clone()).rows(&entries[9]).unwrap();
    assert!(terms.get(7).is_some(), "read after day 7's snapshot, the oldest the host can read the log after");
    assert!(terms.get(5).is_none(), "the log is read from day 7's snapshot, not from an earlier point");
    assert_eq!(terms.through(), Some(9));
}

#[test]
fn a_store_whose_next_command_the_host_no_longer_holds_starts_again_from_a_snapshot() {
    let (log, snapshots, history) = dirs("terms-gap");
    // The store stops at seq 1, and the host no longer holds the log's segments before seq 4. Strike 7, listed at
    // seq 3, cannot be read. Strike 8 is listed at seq 6, after day 5's snapshot, whose log the host holds.
    let entries = logged_days(&log, &[(3, 7), (6, 8)], 10, 2);
    crate::daily_snapshots::publish_activated(&snapshots, 5, 5 * DAY);
    let terms = Arc::new(BinaryTerms::open(&history, 3 * DAY, &[7; 32]));
    for entry in &entries[..2] {
        terms.fold(entry.sequenced.seq, entry.events.as_deref().unwrap());
    }
    for path in std::fs::read_dir(&log).unwrap().map(|entry| entry.unwrap().path()) {
        let first = path.file_name().and_then(|name| crate::log::segment_seq(name.to_str()?));
        if first.is_some_and(|first| first < 4) {
            std::fs::remove_file(path).unwrap();
        }
    }

    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    deriving(log, snapshots, terms.clone()).rows(&entries[9]).unwrap();
    let raised = std::iter::from_fn(|| alerts.try_recv().ok()).filter_map(|line| line.get("alert").cloned());
    assert_eq!(raised.collect::<Vec<_>>(), ["binary_terms_unwritten"], "the lost range raises the Warning");
    assert!(terms.get(7).is_none() && terms.get(8).is_some(), "read again from day 5's snapshot");
    drop(terms);
    let again = BinaryTerms::open(&history, 3 * DAY, &[7; 32]);
    assert_eq!(again.through(), Some(6), "the store's file goes on past the range it cannot read");
}

// ── Helpers ──

fn account(seed: u8) -> AccountId {
    AccountId([seed; 20])
}

/// Returns a rollover's aggregate over `positions` rows. The test does not check its root.
fn aggregate(positions: u64) -> Event {
    Event::FinancingApplied { at: 0, span: 0, positions, accounts: 0, net: Fixed::ZERO, root: B256::ZERO }
}

/// Returns a rollover's aggregate over `rows`, with their root.
fn rooted(rows: &[FinancingRow]) -> Event {
    let (positions, root) = (rows.len() as u64, ChargesTree::new(rows).root());
    Event::FinancingApplied { at: 0, span: 0, positions, accounts: 0, net: Fixed::ZERO, root }
}

/// Returns `count` rows for accounts 1, 2, 2, 3 and so on, each in its own market, in a rollover's order.
fn rows(count: u32) -> Vec<FinancingRow> {
    (0..count)
        .map(|market| FinancingRow {
            account: account(u8::try_from(market.div_ceil(2) + 1).unwrap()),
            market,
            amount: Fixed::from_int(i64::from(market) - 1),
        })
        .collect()
}

/// Returns `count` payouts in `market`, to accounts 1, 2 and so on, in a settlement's order.
fn payouts(market: u32, count: u8) -> Vec<BinaryPayoutRow> {
    (1..=count)
        .map(|seed| BinaryPayoutRow {
            account: account(seed),
            market,
            qty: Fixed::from_int(i64::from(seed) - 2),
            payout: Fixed::from_int(i64::from(seed)),
        })
        .collect()
}

/// Returns a strike's settlement over `rows`, with their root.
fn settled(market: u32, rows: &[BinaryPayoutRow]) -> Event {
    Event::BinarySettled(BinarySettled {
        market,
        strike: Fixed::ONE,
        expiry_ms: 0,
        average: None,
        yes: false,
        void: true,
        holders: rows.len() as u64,
        paid: rows.iter().map(|row| row.payout).sum(),
        payouts_root: engine_core::binary::PayoutsTree::new(rows).root(),
        remaining: 0,
    })
}

fn command(seq: u64, events: Vec<Event>) -> CommandEntry {
    CommandEntry { sequenced: Sequenced { seq, ts: 0, cmd: Command::Tick }, events: Some(events), seal: None }
}

/// A day in milliseconds, the time between two commands of `logged_days`.
const DAY: Millis = 86_400_000;

/// Returns three scratch directories named from `name`: a log, its daily snapshots and a history directory.
fn dirs(name: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let scratch = |part: &str| crate::test_support::scratch_dir(&format!("{name}-{part}"));
    (scratch("log"), scratch("daily"), scratch("history"))
}

/// Writes a log of `count` commands to `dir`, one a day from genesis, `segment` commands a segment, and returns its
/// entries. Each `(seq, market)` in `strikes` lists that market's strike at that seq.
fn logged_days(dir: &std::path::Path, strikes: &[(u64, u32)], count: u64, segment: u64) -> Vec<CommandEntry> {
    let entries: Vec<CommandEntry> = (0..count)
        .map(|seq| {
            let listing = strikes.iter().find(|(at, _)| *at == seq).map(|(_, market)| {
                let kind = ExpiryKind::Daily;
                let (strike, expiry_ms) = (Fixed::from_int(100), 6 * DAY);
                Event::BinaryListed(BinaryListed { market: *market, underlying: 1, kind, strike, expiry_ms })
            });
            let sequenced = Sequenced { seq, ts: seq as Millis * DAY, cmd: Command::Tick };
            CommandEntry { sequenced, events: Some(vec![listing.unwrap_or(Event::AdminApplied)]), seal: None }
        })
        .collect();
    let mut writer = crate::log::SegmentedLog::open(dir, |_| Ok(()))
        .unwrap()
        .into_writer(segment, watch::channel(Manifest::default()).0)
        .unwrap();
    for entry in &entries {
        writer.append(&LogEntry::Command(entry.clone())).unwrap();
    }
    writer.flush().unwrap();
    entries
}

/// Returns a deriver over the log in `log` and the daily snapshots in `snapshots`, folding listings into `terms`.
fn deriving(log: std::path::PathBuf, snapshots: std::path::PathBuf, terms: Arc<BinaryTerms>) -> Deriver {
    let (_, manifest) = watch::channel(Manifest::default());
    Deriver::new(watch::channel(DerivedRows::default()).1, Some((log, manifest)))
        .with_snapshots(Some(snapshots))
        .with_terms(terms)
}
