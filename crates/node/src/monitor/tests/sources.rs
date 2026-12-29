//! The sources the monitor holds the feeds to: the mock's read from each sample's listings, and, under a production
//! build with venue feeds, a source a listing names that no connection quotes.

use crate::config::FeedProvider;

use super::*;

#[test]
fn a_named_source_no_connection_quotes_warns_until_it_is_quoted_or_leaves() {
    let mut cfg = dev_config();
    cfg.feeds.provider = FeedProvider::Venues;
    let fed = Fed::of(&cfg, true);
    let named = |name: &str, leaving: bool| NamedSource { name: name.into(), instruments: vec![None], leaving };
    let btc = |named: Vec<NamedSource>| MarketSample { named, ..market_sample(1, true, Ok(())) };
    let mut unconnected = Unconnected::default();
    let mut check = |sample: Sample| capture(|| unconnected.check(&sample, &fed));
    // Coinbase and Kraken connections quote BTC-USD; no connection quotes it from Alpaca. A run's first check
    // reasserts each healthy source's health, which ends an episode an earlier run left open.
    let first = check(sample(vec![btc(vec![named("coinbase", false), named("kraken", false)])]));
    let healthy =
        ["coinbase", "kraken"].map(|venue| (format!("feed_source_unconnected{{market=1,venue={venue}}}"), None));
    assert_eq!(first.iter().map(|line| (line.key(), line.severity)).collect::<Vec<_>>(), healthy);
    assert!(check(sample(vec![btc(vec![named("coinbase", false), named("kraken", false)])])).is_empty());
    let [alert] = check(sample(vec![btc(vec![named("coinbase", false), named("alpaca", false)])])).try_into().unwrap();
    let key = "feed_source_unconnected{market=1,venue=alpaca}".to_owned();
    assert_eq!((alert.key(), alert.severity), (key.clone(), Some(Severity::Warning)));
    // A pending notice leaving the source out resolves it, and a knock-out market takes its underlying's quotes.
    let [resolved] = check(sample(vec![btc(vec![named("alpaca", true)])])).try_into().unwrap();
    assert_eq!((resolved.key(), resolved.severity), (key, None));
    let knock_out = MarketSample { underlying: Some(1), ..btc(vec![named("alpaca", false)]) };
    assert!(check(sample(vec![knock_out])).is_empty());
    // Without a production build nothing is held to the listings.
    let mut quiet = Unconnected::default();
    assert!(
        capture(|| quiet.check(&sample(vec![btc(vec![named("alpaca", false)])]), &Fed::of(&cfg, false))).is_empty()
    );
}

/// A run's first check warns for a named source no connection quotes, and resolves only the healthy ones.
#[test]
fn a_runs_first_check_warns_for_an_unconnected_source_and_resolves_only_the_healthy() {
    let mut cfg = dev_config();
    cfg.feeds.provider = FeedProvider::Venues;
    let fed = Fed::of(&cfg, true);
    let named = |name: &str| NamedSource { name: name.into(), instruments: vec![None], leaving: false };
    let btc = MarketSample { named: vec![named("coinbase"), named("alpaca")], ..market_sample(1, true, Ok(())) };
    let lines = capture(|| Unconnected::default().check(&sample(vec![btc]), &fed));
    let keyed: Vec<_> = lines.iter().map(|line| (line.key(), line.severity)).collect();
    let key = |venue: &str| format!("feed_source_unconnected{{market=1,venue={venue}}}");
    assert_eq!(keyed, [(key("alpaca"), Some(Severity::Warning)), (key("coinbase"), None)]);
}

#[test]
fn the_mock_is_monitored_by_the_sources_each_listing_in_force_names() {
    let fed = Fed::of(&dev_config(), false);
    let named = NamedSource { name: "coinbase".into(), instruments: vec![None], leaving: false };
    let listed = sample(vec![MarketSample { named: vec![named], ..market_sample(1, true, Ok(())) }]);
    assert_eq!(fed.sources(&listed)[&1], BTreeSet::from(["coinbase".to_owned()]));
    let unsourced = sample(vec![market_sample(1, true, Ok(()))]);
    assert_eq!(fed.sources(&unsourced)[&1], ["mock-a", "mock-b", "mock-c"].map(str::to_owned).into());
}

/// A sample names each source a futures market's current listing names, with the front and next contracts the listing
/// maps to it, and whether a change waiting for the market leaves it out.
#[test]
fn a_sample_names_each_listed_source_with_its_contracts_and_whether_a_waiting_change_drops_it() {
    use chrono::DateTime;
    use engine_core::futures::FuturesContract;
    use engine_core::listing_bounds::ListingNotice;
    use engine_core::market::{ListedSource, MarketSpec};
    let mut cfg = dev_config();
    let us500 = cfg.genesis.markets.iter().find(|m| m.id == 20).expect("US 500").clone();
    let es = |name: &str, from: Millis| FuturesContract {
        contract: name.into(),
        from: DateTime::from_timestamp_millis(from).expect("in range"),
    };
    let contracts = vec![es("ESZ6", T0 - 86_400_000), es("ESH7", T0 + 3_600_000), es("ESM7", T0 + 90 * 86_400_000)];
    cfg.genesis.markets.push(MarketSpec { id: 70, symbol: "ES70".into(), contracts, ..us500 });
    let source = |name: &str, codes: &[&str]| ListedSource {
        name: name.into(),
        product: "ES".into(),
        contracts: codes.iter().map(|code| ((*code).to_owned(), (*code).to_owned())).collect(),
    };
    let listed = vec![source("massive", &["ESZ6", "ESH7", "ESM7"]), source("tradermade", &["ESZ6", "ESM7"])];
    let notice =
        ListingNotice { markup_bps: None, sources: Some(listed[..1].to_vec()), ..ListingNotice::markup(0, T0) };
    let mut state = serde_json::to_value(engine_of(&cfg)).unwrap();
    state["markets"]["70"]["spec"]["sources"] = serde_json::to_value(&listed).unwrap();
    state["operator_bounds"]["markups"]["70"] = serde_json::to_value(notice).unwrap();
    let mut engine: Engine = serde_json::from_value(state).unwrap();
    engine.restore_indexes();
    let named = Sample::of(&engine).markets.into_iter().find(|m| m.id == 70).expect("ES70").named;
    let contracts = |codes: &[&str]| codes.iter().map(|code| Some((*code).to_owned())).collect::<Vec<_>>();
    assert_eq!(
        named,
        [
            NamedSource { name: "massive".into(), instruments: contracts(&["ESZ6", "ESH7"]), leaving: false },
            NamedSource { name: "tradermade".into(), instruments: contracts(&["ESZ6"]), leaving: true },
        ]
    );
}

/// A source the config no longer feeds a market from, as when a relisting drops one the mock quoted, leaves the quote
/// metrics, while the others stay.
#[test]
fn a_source_no_longer_fed_leaves_the_quote_metrics() {
    let (metrics, mut recorded) = (Metrics::new(), Recorded::default());
    let btc = sample(vec![market_sample(1, true, Ok(()))]);
    let fed = |venues: &[&str]| BTreeMap::from([(1, venues.iter().map(|venue| (*venue).to_owned()).collect())]);
    btc.record(&metrics, &fed(&["coinbase", "bitstamp"]), T0, &mut recorded);
    assert!(metrics.encode().contains("venue=\"bitstamp\""));
    btc.record(&metrics, &fed(&["coinbase"]), T0, &mut recorded);
    let text = metrics.encode();
    assert!(text.contains("venue=\"coinbase\"") && !text.contains("venue=\"bitstamp\""), "{text}");
}

/// An episode an earlier run left open for a source a relisting dropped while the node was down is resolved by the
/// run's first check, which does not raise it; one it raises again stays open, and a later check resolves nothing more.
#[test]
fn a_runs_first_check_resolves_a_restored_episode_for_a_source_no_listing_names() {
    let mut cfg = dev_config();
    cfg.feeds.provider = FeedProvider::Venues;
    let key = |venue: &str| format!("feed_source_unconnected{{market=1,venue={venue}}}");
    let restored = [key("bitstamp"), key("alpaca"), "market_no_price{market=1}".to_owned()];
    let fed = Fed::of(&cfg, true).restoring(&restored);
    let named = |name: &str| NamedSource { name: name.into(), instruments: vec![None], leaving: false };
    let btc = MarketSample { named: vec![named("coinbase"), named("alpaca")], ..market_sample(1, true, Ok(())) };
    let sample = sample(vec![btc]);
    let mut unconnected = Unconnected::default();
    let lines = capture(|| unconnected.check(&sample, &fed));
    let keyed: Vec<_> = lines.iter().map(|line| (line.key(), line.severity)).collect();
    // Alpaca is named with no connection, so it is raised again; Bitstamp is named by no listing, so it is resolved.
    let expected = [(key("alpaca"), Some(Severity::Warning)), (key("bitstamp"), None), (key("coinbase"), None)];
    assert_eq!(keyed, expected);
    assert!(capture(|| unconnected.check(&sample, &fed)).is_empty());
}
