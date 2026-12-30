use std::sync::mpsc;

use engine_core::types::AssetClass;

use super::*;
use crate::test_support::scratch_dir;
use crate::vote::tests::{BTC, EUR, TS, listing, mark_checked, prices, write_segment};

/// A market listed during the read, as an index.
const US500: MarketId = 20;

#[test]
fn the_first_read_takes_the_listings_before_the_start_and_only_the_quotes_after_it() {
    let dir = scratch_dir("watch-quotes-tail").join("copy");
    write_segment(&dir, 1, &[listing(1, BTC, AssetClass::Crypto), prices(2, BTC, &[("coinbase", "100", TS, None)])]);
    let mut tail = Tail::default();
    assert!(tail.read(&dir, u64::MAX).unwrap().quotes.is_empty(), "nothing is read of an unchecked copy");
    mark_checked(&dir);
    let read = tail.read(&dir, u64::MAX).unwrap();
    assert!(read.quotes.is_empty(), "the quotes logged before the start are not taken");
    assert_eq!(read.listings.iter().map(|spec| spec.id).collect::<Vec<_>>(), [BTC]);
    assert_eq!(tail.class_at(BTC, 2), Some(AssetClass::Crypto));
    write_segment(
        &dir,
        3,
        &[
            listing(3, EUR, AssetClass::Fx),
            prices(4, BTC, &[("coinbase", "101", TS + 1, None), ("kraken", "102", TS, None)]),
        ],
    );
    let read = tail.read(&dir, u64::MAX).unwrap();
    assert_eq!(taken(&read), [(4, "coinbase", "101".into()), (4, "kraken", "102".into())]);
    assert_eq!(read.quotes[0].0.stamp, TS, "the command's stamp");
    assert!(read.quotes.iter().all(|(_, class)| *class == Some(AssetClass::Crypto)));
    assert_eq!((tail.class_at(EUR, 3), tail.class_at(EUR, 2)), (Some(AssetClass::Fx), None));
    assert!(tail.read(&dir, u64::MAX).unwrap().quotes.is_empty(), "each quote is taken once");
}

#[test]
fn a_copy_checked_afresh_starts_again_at_its_end() {
    let dir = scratch_dir("watch-quotes-tail-fresh").join("copy");
    write_segment(&dir, 1, &[listing(1, BTC, AssetClass::Crypto)]);
    mark_checked(&dir);
    let mut tail = Tail::default();
    tail.read(&dir, u64::MAX).unwrap();
    write_segment(&dir, 2, &[prices(2, BTC, &[("coinbase", "100", TS, None)])]);
    check_afresh(&dir);
    assert!(tail.read(&dir, u64::MAX).unwrap().quotes.is_empty(), "a copy checked afresh is read from its end");
}

/// A read whose budget is a line at a time takes every quote logged after the start once, in log order, over as many
/// polls as it needs.
#[test]
fn a_read_over_several_polls_within_its_budget_takes_each_quote_once() {
    let dir = scratch_dir("watch-quotes-tail-budget").join("copy");
    write_segment(&dir, 1, &[listing(1, BTC, AssetClass::Crypto)]);
    mark_checked(&dir);
    let mut tail = Tail::default();
    tail.read(&dir, u64::MAX).unwrap();
    let logged: Vec<LogEntry> = (2..12).map(|seq| prices(seq, BTC, &[("coinbase", "100", TS, None)])).collect();
    write_segment(&dir, 2, &logged[..5]);
    write_segment(&dir, 7, &logged[5..]);
    let mut seqs = Vec::new();
    for _ in 0..20 {
        seqs.extend(tail.read(&dir, 1).unwrap().quotes.into_iter().map(|(logged, _)| logged.seq));
    }
    assert_eq!(seqs, (2..12).collect::<Vec<_>>());
}

/// A copy cut back below where the read stopped takes nothing it took twice: it is read again from its end then, as a
/// copy checked afresh is, and its listings and classes are found again by a new scan of the segments before it.
#[test]
fn a_copy_cut_back_below_the_read_takes_nothing_twice_and_finds_its_listings_again() {
    let dir = scratch_dir("watch-quotes-tail-cut").join("copy");
    write_segment(&dir, 1, &[listing(1, BTC, AssetClass::Crypto)]);
    mark_checked(&dir);
    let mut tail = Tail::default();
    tail.read(&dir, u64::MAX).unwrap();
    let quote = |seq: u64, mid: &str| prices(seq, BTC, &[("coinbase", mid, TS, None)]);
    write_segment(&dir, 2, &[quote(2, "100"), quote(3, "100")]);
    assert_eq!(taken(&tail.read(&dir, u64::MAX).unwrap()).len(), 2);
    // Cut back to seq 2, and written again past it with longer lines, so the copy holds another line across the place
    // where the read stopped.
    write_segment(&dir, 2, &[quote(2, "100"), quote(3, "100.000001"), quote(4, "100.000001")]);
    let cut = tail.read(&dir, u64::MAX).unwrap();
    assert!(cut.quotes.is_empty(), "a quote was taken twice");
    write_segment(&dir, 2, &[quote(2, "100"), quote(3, "100.000001"), quote(4, "100.000001"), quote(5, "101")]);
    tail.await_scan();
    let read = tail.read(&dir, u64::MAX).unwrap();
    assert_eq!(taken(&read), [(5, "coinbase", "101".into())]);
    assert_eq!(read.quotes[0].1, Some(AssetClass::Crypto));
    let listed: Vec<MarketId> = cut.listings.iter().chain(&read.listings).map(|spec| spec.id).collect();
    assert_eq!(listed, [BTC], "the listing is found again, once");
}

/// The quotes logged after the start are taken at once while a scan reads the segments before it: one whose market
/// only the scan's listings name waits for it and is then taken with that market's class, one whose market the read
/// itself listed goes at once, and the listings go out in log order. The check is told a market's class at a seq only
/// once the scan has reported and the read has passed the seq, and only of the copy read.
#[test]
fn a_quote_of_a_market_listed_before_the_start_waits_for_the_scan_and_takes_its_class() {
    let dir = scratch_dir("watch-quotes-tail-scan").join("copy");
    write_segment(&dir, 1, &[listing(1, BTC, AssetClass::Crypto), listing(2, EUR, AssetClass::Fx)]);
    write_segment(&dir, 3, &[prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    mark_checked(&dir);
    let (release, gate) = mpsc::channel();
    let mut tail = Tail::default();
    tail.gate_scan(gate);
    let read = tail.read(&dir, u64::MAX).unwrap();
    assert!(read.quotes.is_empty() && read.listings.is_empty());
    write_segment(
        &dir,
        4,
        &[
            prices(4, BTC, &[("coinbase", "101", TS, None)]),
            listing(5, US500, AssetClass::Index),
            prices(6, US500, &[("massive", "6000", TS, None)]),
        ],
    );
    let read = tail.read(&dir, u64::MAX).unwrap();
    assert_eq!(classed(&read), [(6, Some(AssetClass::Index))], "only the quote whose class the read knows goes");
    assert!(read.listings.is_empty(), "a listing went ahead of the scan's");
    let generation = checked(&dir).unwrap().expect("a checked copy");
    assert_eq!(tail.class_of(generation, BTC, 3), None, "the check is told no class while the scan runs");

    release.send(()).unwrap();
    tail.await_scan();
    let read = tail.read(&dir, u64::MAX).unwrap();
    assert_eq!(classed(&read), [(4, Some(AssetClass::Crypto))]);
    assert_eq!(read.listings.iter().map(|spec| spec.id).collect::<Vec<_>>(), [BTC, EUR, US500]);
    write_segment(&dir, 7, &[prices(7, EUR, &[("massive", "1.1", TS, None)])]);
    assert_eq!(classed(&tail.read(&dir, u64::MAX).unwrap()), [(7, Some(AssetClass::Fx))], "the scan's class, at once");
    assert_eq!(tail.class_of(generation, BTC, 3), Some(Some(AssetClass::Crypto)), "the scan's class, to the check");
    assert_eq!(tail.class_of(generation, US500, 4), Some(None), "no listing at or before the seq");
    assert_eq!(tail.class_of(generation, BTC, 8), None, "past the last command read");
    check_afresh(&dir);
    let fresh = checked(&dir).unwrap().expect("a checked copy");
    assert_eq!(tail.class_of(fresh, BTC, 3), None, "a copy the read has not read");
}

/// Past the cap on the quotes that wait for the scan, the soonest due is let go with no class, and the rest wait.
#[test]
fn past_the_cap_the_soonest_quote_waiting_for_the_scan_is_let_go() {
    let dir = scratch_dir("watch-quotes-tail-scan-cap").join("copy");
    write_segment(&dir, 1, &[listing(1, BTC, AssetClass::Crypto)]);
    write_segment(&dir, 2, &[]);
    mark_checked(&dir);
    let (release, gate) = mpsc::channel();
    let mut tail = Tail { waiting: Waiting::with_cap(1), ..Tail::default() };
    tail.gate_scan(gate);
    tail.read(&dir, u64::MAX).unwrap();
    let quotes =
        [prices(3, BTC, &[("coinbase", "101", TS + 1, None)]), prices(4, BTC, &[("coinbase", "100", TS, None)])];
    write_segment(&dir, 3, &quotes);
    assert_eq!(classed(&tail.read(&dir, u64::MAX).unwrap()), [(4, None)], "the one due soonest is let go");
    release.send(()).unwrap();
    tail.await_scan();
    assert_eq!(classed(&tail.read(&dir, u64::MAX).unwrap()), [(3, Some(AssetClass::Crypto))]);
}

/// A copy checked afresh while its scan runs has that scan let go and another started, and the quotes that waited for
/// the first are let go with no class.
#[test]
fn a_copy_checked_afresh_during_its_scan_lets_the_quotes_that_waited_go() {
    let dir = scratch_dir("watch-quotes-tail-scan-fresh").join("copy");
    write_segment(&dir, 1, &[listing(1, BTC, AssetClass::Crypto)]);
    write_segment(&dir, 2, &[prices(2, BTC, &[("coinbase", "100", TS, None)])]);
    mark_checked(&dir);
    let (_release, gate) = mpsc::channel::<()>();
    let mut tail = Tail::default();
    tail.gate_scan(gate);
    tail.read(&dir, u64::MAX).unwrap();
    write_segment(&dir, 3, &[prices(3, BTC, &[("coinbase", "101", TS, None)])]);
    assert!(tail.read(&dir, u64::MAX).unwrap().quotes.is_empty(), "the quote waits for the scan");
    check_afresh(&dir);
    let fresh = tail.read(&dir, u64::MAX).unwrap();
    assert_eq!(classed(&fresh), [(3, None)], "the quote that waited is let go, and taken once");
    tail.await_scan();
    let read = tail.read(&dir, u64::MAX).unwrap();
    assert!(read.quotes.is_empty());
    let listed: Vec<MarketId> = fresh.listings.iter().chain(&read.listings).map(|spec| spec.id).collect();
    assert_eq!(listed, [BTC], "the new scan reports, though the first never does");
}

// ── Helpers ──

/// Each quote `read` took, as its seq, source and mid.
fn taken(read: &Read) -> Vec<(u64, &str, String)> {
    read.quotes.iter().map(|(q, _)| (q.seq, q.quote.source.as_str(), q.quote.mid.to_string())).collect()
}

/// Each quote `read` took, as its seq and class.
fn classed(read: &Read) -> Vec<(u64, Option<AssetClass>)> {
    read.quotes.iter().map(|(logged, class)| (logged.seq, *class)).collect()
}

/// Checks the copy in `dir` afresh: a new mark, made while the old one stands so it takes another inode, put in its
/// place.
fn check_afresh(dir: &Path) {
    let (mark, fresh) = (dir.join(crate::standby::backfill::CHECKED), dir.join("checked.fresh"));
    std::fs::File::create(&fresh).unwrap();
    std::fs::rename(&fresh, &mark).unwrap();
}
