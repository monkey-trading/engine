use engine_core::types::AssetClass;

use super::*;
use crate::test_support::scratch_dir;
use crate::vote::tests::{BTC, EUR, TS, listing, mark_checked, prices, write_segment};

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
    let taken: Vec<(u64, &str, String)> =
        read.quotes.iter().map(|q| (q.seq, q.quote.source.as_str(), q.quote.mid.to_string())).collect();
    assert_eq!(taken, [(4, "coinbase", "101".into()), (4, "kraken", "102".into())]);
    assert_eq!(read.quotes[0].stamp, TS, "the command's stamp");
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
    // A new mark, made while the old one stands so it takes another inode, put in its place: a copy checked afresh.
    let (mark, fresh) = (dir.join(crate::standby::backfill::CHECKED), dir.join("checked.fresh"));
    std::fs::File::create(&fresh).unwrap();
    std::fs::rename(&fresh, &mark).unwrap();
    assert!(tail.read(&dir, u64::MAX).unwrap().quotes.is_empty(), "a copy checked afresh is read from its end");
}
