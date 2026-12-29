//! Binary options markets in the monitor: fed through their underlying, and gone from the metrics once settled.

use super::*;

/// An engine-listed binary option is fed where its underlying is, takes no inherited quote times, and once it settles
/// leaves no label set behind.
#[test]
fn a_binary_option_is_fed_through_its_underlying_and_leaves_no_metrics_once_it_settles() {
    const BINARY: MarketId = 0x4000_0000;
    let binary = |price| MarketSample { underlying: Some(BTC), binary: true, ..market_sample(BINARY, true, price) };
    let both = sample(vec![market_sample(BTC, true, Ok(())), binary(Ok(()))]);
    // Fed through BTC-USD, the binary is never named unfed.
    let lines =
        capture(|| NoPrice::new(BTreeSet::from([BTC])).check(&both, Instant::now(), Duration::from_secs(5), true));
    assert!(lines.iter().all(|line| !line.key().contains(&format!("market={BINARY}"))), "{lines:?}");
    let sources = BTreeMap::from([(BTC, BTreeSet::from(["coinbase".to_owned()]))]);
    let metrics = Metrics::new();
    let mut recorded = Recorded::default();
    both.record(&metrics, &sources, T0, &mut recorded);
    let text = metrics.encode();
    assert!(text.contains(&format!("engine_market_open{{market=\"{BINARY}\"}}")), "{text}");
    assert!(!text.contains(&format!("engine_quote_timestamp_seconds{{market=\"{BINARY}\"")), "{text}");
    // Once the series settles and leaves the sample, so do its labels; the underlying's stay.
    let later = sample(vec![market_sample(BTC, true, Ok(()))]);
    later.record(&metrics, &sources, T0, &mut recorded);
    let text = metrics.encode();
    assert!(!text.contains(&format!("{{market=\"{BINARY}\"}}")), "{text}");
    assert!(text.contains(&format!("{{market=\"{BTC}\"}}")), "{text}");
    assert_eq!(recorded.markets, BTreeSet::from([BTC]));
}

/// A market that vanishes from the sample resolves its open `market_no_price` episode and forgets its `market_unfed`
/// naming, so a market listed again under its id is named afresh.
#[test]
fn a_market_the_engine_no_longer_lists_resolves_its_episode() {
    let after = Duration::from_secs(5);
    let t0 = Instant::now();
    let stale = || Err(PriceError::Stale { fresh: 0, needed: 2 });
    let binary = || MarketSample { underlying: Some(1), binary: true, ..market_sample(7, true, stale()) };
    let mut no_price = NoPrice::new(BTreeSet::from([1]));
    let with = || sample(vec![market_sample(1, true, Ok(())), binary()]);
    let keys = |lines: Vec<crate::alerts::AlertLine>| lines.iter().map(|line| line.key()).collect::<Vec<_>>();
    assert!(keys(capture(|| no_price.check(&with(), t0, after, true))).is_empty());
    assert_eq!(keys(capture(|| no_price.check(&with(), t0 + after, after, true))), ["market_no_price{market=7}"]);
    let without = sample(vec![market_sample(1, true, Ok(()))]);
    let lines = capture(|| no_price.check(&without, t0 + after, after, true));
    assert_eq!(keys(lines), ["market_no_price{market=7}"], "the episode resolves with the market");
    assert!(capture(|| no_price.check(&without, t0 + after, after, true)).is_empty(), "once");
}
