use super::*;

fn price(raw: i64) -> Fixed {
    Fixed::from_int(raw)
}

/// A stop the model follows: where it attached, the best a brute-force scan finds since, and whether it
/// is a long's.
struct Stop {
    long: bool,
    since: u64,
    attached_at: usize,
}

/// A deterministic walk of prices around 1,000.
fn walk(len: usize) -> Vec<i64> {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut at = 1_000;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            at += (state % 21) as i64 - 10;
            at.max(1)
        })
        .collect()
}

#[test]
fn the_best_since_an_attach_is_the_extreme_of_every_mid_after_it() {
    let mids = walk(2_000);
    let mut peaks = TrailPeaks::default();
    let mut stops: Vec<Stop> = Vec::new();
    for (at, mid) in mids.iter().enumerate() {
        let mid = price(*mid);
        // Every seventh price attaches a long and every eleventh a short, and every thirteenth releases
        // the oldest stop of the side its position names.
        if at % 7 == 0 {
            let merged = peaks.attach(true, mid);
            peaks.observe(false, mid);
            stops.push(Stop { long: true, since: merged.seq, attached_at: at });
        } else if at % 11 == 0 {
            let merged = peaks.attach(false, mid);
            peaks.observe(true, mid);
            stops.push(Stop { long: false, since: merged.seq, attached_at: at });
        } else {
            peaks.observe(true, mid);
            peaks.observe(false, mid);
        }
        if at % 13 == 0 && !stops.is_empty() {
            let gone = stops.remove(0);
            assert!(peaks.release(gone.long, gone.since).is_some());
        }
        for stop in &stops {
            let seen = mids[stop.attached_at..=at].iter().map(|raw| price(*raw));
            let expected = if stop.long { seen.max() } else { seen.min() }.unwrap();
            assert_eq!(peaks.best(stop.long, stop.since), Some(expected), "stop attached at {}", stop.attached_at);
        }
        assert_eq!(peaks.held() as usize, stops.len());
    }
}

#[test]
fn an_entry_is_removed_with_its_last_stop_and_a_side_holds_no_more_entries_than_stops() {
    let mut peaks = TrailPeaks::default();
    let first = peaks.attach(true, price(100));
    let second = peaks.attach(true, price(90));
    assert_eq!(peaks.side(true).len(), 2, "a lower mid leaves the entry above it");
    assert_eq!(peaks.release(true, second.seq), Some(second.seq));
    assert_eq!(peaks.side(true).len(), 1);
    assert_eq!(peaks.release(true, first.seq), Some(first.seq));
    assert!(peaks.is_empty());
}

#[test]
fn a_new_extreme_takes_the_place_of_the_entries_it_passes_and_counts_their_stops() {
    let mut peaks = TrailPeaks::default();
    let high = peaks.attach(true, price(100));
    let middle = peaks.attach(true, price(95));
    let low = peaks.attach(true, price(90));
    assert!(high.popped.is_empty() && middle.popped.is_empty() && low.popped.is_empty());
    let merged = peaks.observe(true, price(101)).expect("101 beats every entry");
    assert_eq!(merged.popped, vec![low.seq, middle.seq, high.seq]);
    assert_eq!(peaks.side(true).iter().collect::<Vec<_>>(), [(&merged.seq, &Peak { price: price(101), stops: 3 })]);
    assert!(peaks.observe(true, price(100)).is_none(), "a mid below the best moves nothing");
    // A mid equal to the best takes the entry's place too, so equal prices share one entry.
    assert!(peaks.observe(true, price(101)).is_some());
    assert_eq!(peaks.side(true).len(), 1);
}

#[test]
fn a_side_with_no_stop_takes_no_entry_from_a_mid() {
    let mut peaks = TrailPeaks::default();
    assert!(peaks.observe(true, price(100)).is_none());
    assert!(peaks.is_empty());
}

#[test]
fn a_short_follows_the_lowest_mid() {
    let mut peaks = TrailPeaks::default();
    let short = peaks.attach(false, price(100));
    peaks.observe(false, price(95));
    peaks.observe(false, price(97));
    assert_eq!(peaks.best(false, short.seq), Some(price(95)));
    assert_eq!(peaks.best(true, short.seq), None);
}

#[test]
fn scaling_keeps_an_entry_the_scale_cannot_price_until_it_is_removed_with_its_stops() {
    let mut peaks = TrailPeaks::default();
    let kept = peaks.attach(true, price(100));
    let lost = peaks.attach(true, price(50));
    let failed = peaks.scaled_keeping(|_, value| (value > price(60)).then_some(value + price(1)));
    assert_eq!(failed, vec![(true, lost.seq)]);
    // Until it is removed, the entry stays at its price with its stop, so its stop still finds it.
    assert_eq!(
        (peaks.held(), peaks.covering(true, lost.seq)),
        (2, Some((lost.seq, Peak { price: price(50), stops: 1 })))
    );
    assert_eq!(peaks.best(true, kept.seq), Some(price(101)));
    peaks.remove_lost(&failed);
    assert_eq!((peaks.held(), peaks.covering(true, lost.seq)), (1, None));
    assert_eq!(peaks.best(true, kept.seq), Some(price(101)));
}
