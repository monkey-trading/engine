use super::*;
use crate::common::{BTC, Harness};
use crate::volume_tier::TierMargin;

#[test]
fn an_encoded_spec_reads_and_encodes_as_the_spec_and_decodes_once_read() {
    let spec = (*Harness::new().engine.markets[&BTC].spec).clone();
    let json = serde_json::to_string(&spec).expect("a spec encodes");
    let lazy = encoded(&json, spec.quote_currency);
    assert!(!lazy.is_decoded());
    assert_eq!(lazy.json(), Some(json.as_bytes()), "its JSON is as given");
    assert_eq!(lazy.quote_currency(), spec.quote_currency);
    assert!(!lazy.is_decoded(), "its quote currency reads without decoding it");
    assert_eq!(*lazy, spec);
    assert!(lazy.is_decoded());
    let copy = encoded(&json, spec.quote_currency).duplicate();
    assert!(!copy.is_decoded(), "a copy of an encoded spec stays encoded");
    assert_eq!(copy.json(), Some(json.as_bytes()));
    assert_eq!(serde_json::to_string(&copy).expect("encodes"), json, "it encodes as the spec");
}

#[test]
fn a_changed_spec_encodes_as_changed_and_not_as_given() {
    let spec = (*Harness::new().engine.markets[&BTC].spec).clone();
    let json = serde_json::to_string(&spec).expect("a spec encodes");
    let mut lazy = encoded(&json, spec.quote_currency);
    lazy.max_slippage_bps += 1;
    assert_eq!(lazy.json(), None, "a change drops the JSON given");
    let changed = MarketSpec { max_slippage_bps: spec.max_slippage_bps + 1, ..spec.clone() };
    assert_eq!(serde_json::to_string(&lazy).expect("encodes"), serde_json::to_string(&changed).expect("encodes"));
    assert_eq!(serde_json::from_str::<LazySpec>(&json).expect("decodes").deref(), &spec);
}

#[test]
fn whether_a_spec_names_a_binary_reads_from_its_json_as_from_the_spec() {
    let plain = (*Harness::new().engine.markets[&BTC].spec).clone();
    let terms = crate::common::binaries::params().underlyings[0].expiries[0].clone();
    let strike = BinarySpec {
        underlying: BTC,
        kind: terms.kind,
        strike: crate::Fixed::from_int(100),
        expiry_ms: 0,
        terms: Box::new(terms),
        model: 0,
    };
    let binary = MarketSpec { binary: Some(strike), ..plain.clone() };
    for spec in [plain, binary] {
        let json = serde_json::to_string(&spec).expect("a spec encodes");
        let lazy = encoded(&json, spec.quote_currency);
        assert_eq!(lazy.is_binary(), Some(spec.binary.is_some()), "{}", spec.symbol);
        assert!(!lazy.is_decoded(), "{}: whether it names a binary reads its JSON alone", spec.symbol);
        assert_eq!(LazySpec::new(spec.clone()).is_binary(), Some(spec.binary.is_some()));
    }
}

#[test]
fn a_listings_sources_leave_whether_it_names_a_binary_read_as_from_the_spec() {
    // In protocol version `V122` and later, a listing lists its sources after its binary. A binary's listing lists no
    // sources, so a spec with sources has no binary member. A source may map a contract coded `binary`. The pass over
    // the members stops at the sources, so it does not read that contract as the member.
    let plain = (*Harness::new().engine.markets[&BTC].spec).clone();
    let source = |contracts: &[(&str, &str)]| crate::market::ListedSource {
        name: "venue0".into(),
        product: "BTC-USD".into(),
        contracts: contracts.iter().map(|(code, symbol)| (code.to_string(), symbol.to_string())).collect(),
    };
    let sourced = MarketSpec { sources: vec![source(&[])], ..plain.clone() };
    let json = serde_json::to_string(&sourced).expect("a spec encodes");
    let lazy = encoded(&json, sourced.quote_currency);
    assert_eq!(lazy.is_binary(), Some(false));
    assert!(!lazy.is_decoded(), "a spec with sources and no binary has no binary member");
    let keyed = MarketSpec { sources: vec![source(&[("A", "a"), ("binary", "b")])], ..plain };
    let json = serde_json::to_string(&keyed).expect("a spec encodes");
    let lazy = encoded(&json, keyed.quote_currency);
    assert_eq!(lazy.is_binary(), Some(false));
    assert!(!lazy.is_decoded(), "a contract named `binary` is not the member");
}

#[test]
fn a_binary_member_of_something_the_spec_holds_is_not_the_specs_own() {
    // A spec whose JSON holds a binary's JSON one object down: the pass over the spec's members skips it.
    let terms = crate::common::binaries::params().underlyings[0].expiries[0].clone();
    let strike = BinarySpec {
        underlying: BTC,
        kind: terms.kind,
        strike: crate::Fixed::from_int(100),
        expiry_ms: 0,
        terms: Box::new(terms),
        model: 0,
    };
    let strike = serde_json::to_string(&strike).expect("a binary encodes");
    let spec = |members: &str| format!(r#"{{"a":1,"min_order_notional":"0"{members}}}"#);
    let nested = spec(&format!(r#","option":{{"b":2,"binary":{strike}}}"#));
    assert_eq!(encoded(&nested, QuoteCurrency::Usd).is_binary(), Some(false));
    assert_eq!(encoded(&spec(&format!(r#","binary":{strike}"#)), QuoteCurrency::Usd).is_binary(), Some(true));
    assert_eq!(encoded(&spec(""), QuoteCurrency::Usd).is_binary(), Some(false));
}

#[test]
fn json_that_is_no_spec_s_is_read_without_a_panic() {
    // A forged witness's JSON, which the step reads before its check and then refuses, as the leaf's hash differs.
    for json in [r#"{"a":1,"min_order_notional":"0","binary":{"x":1}}"#, r#"{"a":1,"binary":{"model":0}}"#, "{[", "}"] {
        let lazy = encoded(json, QuoteCurrency::Usd);
        let said = lazy.is_binary();
        assert!(!lazy.is_decoded(), "{json}");
        assert!(said.is_none_or(|binary| binary == json.contains("min_order_notional")), "{json}: {said:?}");
    }
}

#[test]
fn an_encoded_spec_reads_the_members_units_take_of_every_market_without_decoding() {
    let h = Harness::new();
    let btc = (*h.engine.markets[&BTC].spec).clone();
    let knock_out =
        crate::knock_out::KnockOutSpec { direction: crate::knock_out::KnockOutDirection::Bull, underlying: BTC };
    let mut specs: Vec<MarketSpec> = h.engine.markets.values().map(|market| (*market.spec).clone()).collect();
    let from = chrono::DateTime::from_timestamp(1_700_000_000, 0).expect("a time");
    let contracts = vec![crate::futures::FuturesContract { contract: "BTCZ6".into(), from }];
    specs.push(MarketSpec { id: 899, contracts, ..btc.clone() });
    specs.push(MarketSpec { id: 900, knock_out: Some(knock_out), ..btc.clone() });
    specs.push(MarketSpec { id: 902, guaranteed_stop: Some(crate::common::guaranteed::SPEC_V102), ..btc.clone() });
    let terms = crate::common::binaries::params().underlyings[0].expiries[0].clone();
    let strike = crate::Fixed::from_int(100);
    let binary =
        BinarySpec { underlying: BTC, kind: terms.kind, strike, expiry_ms: 0, terms: Box::new(terms), model: 0 };
    specs.push(MarketSpec { id: 901, binary: Some(binary), ..btc.clone() });
    let (distance, floor) = (Some(30), Some(crate::Fixed::from_int(2)));
    let weekend = 250;
    let levels = MarketSpec { min_level_distance_bps: distance, markout_floor_bps: floor, ..btc.clone() };
    specs.push(MarketSpec { id: 903, weekend_margin_bps: weekend, ..levels });
    specs.push(MarketSpec { id: 904, min_level_distance_bps: None, markout_floor_bps: None, ..btc });
    for spec in specs {
        let json = serde_json::to_string(&spec).expect("a spec encodes");
        let lazy = encoded(&json, spec.quote_currency);
        assert_eq!(*lazy.schedule(), spec.schedule, "{}", spec.symbol);
        assert_eq!(*lazy.price_rules(), spec.price_rules, "{}", spec.symbol);
        assert_eq!(lazy.spread_tiers(), spec.spread_tiers.as_slice(), "{}", spec.symbol);
        assert_eq!(*lazy.financing(), spec.financing, "{}", spec.symbol);
        assert_eq!(lazy.contracts(), spec.contracts.as_slice(), "{}", spec.symbol);
        assert_eq!(lazy.knock_out(), spec.knock_out, "{}", spec.symbol);
        assert_eq!(lazy.guaranteed_stop(), spec.guaranteed_stop, "{}", spec.symbol);
        assert_eq!(lazy.derived_mark(), spec.derived_mark(), "{}", spec.symbol);
        assert_eq!(lazy.option(), spec.option.as_ref(), "{}", spec.symbol);
        assert_eq!(lazy.binary_underlying(), spec.binary.as_ref().map(|binary| binary.underlying), "{}", spec.symbol);
        assert_eq!(lazy.binary(), spec.binary.as_ref(), "{}", spec.symbol);
        assert_eq!(lazy.id(), spec.id, "{}", spec.symbol);
        assert_eq!(lazy.asset_class(), spec.asset_class, "{}", spec.symbol);
        assert_eq!(lazy.max_slippage_bps(), spec.max_slippage_bps, "{}", spec.symbol);
        assert_eq!(lazy.min_order_notional(), spec.min_order_notional, "{}", spec.symbol);
        assert_eq!(lazy.markout_floor_bps(), spec.markout_floor_bps, "{}", spec.symbol);
        assert_eq!(lazy.weekend_margin_bps(), spec.weekend_margin_bps, "{}", spec.symbol);
        assert_eq!(lazy.min_level_distance_bps(), spec.min_level_distance_bps, "{}", spec.symbol);
        assert_eq!(lazy.is_plain(), spec.is_plain(), "{}", spec.symbol);
        let tiers = [TierMargin::NONE, TierMargin { floor_bps: 150, discount_bps: 1_500, weekend_bps: 400 }];
        for (margin, notional) in tiers.into_iter().flat_map(|margin| [1, 700_000, 90_000_000].map(|n| (margin, n))) {
            let notional = crate::Fixed::from_int(notional);
            let up = crate::fixed::Rounding::Up;
            assert_eq!(lazy.margin_for(notional, up), spec.margin_for(notional, up), "{}", spec.symbol);
            assert_eq!(lazy.tier_margin_for(margin), spec.tier_margin_for(margin), "{}", spec.symbol);
            let floored =
                (lazy.floored_margin_for(notional, margin, up), spec.floored_margin_for(notional, margin, up));
            assert_eq!(floored.0, floored.1, "{}", spec.symbol);
            assert_eq!(lazy.max_leverage(margin), spec.max_leverage(margin), "{}", spec.symbol);
        }
        assert!(!lazy.is_decoded(), "{}: each member reads from its JSON alone", spec.symbol);
        // After a change, each accessor reads the changed spec's members.
        let mut changed = encoded(&json, spec.quote_currency);
        assert_eq!(*changed.price_rules(), spec.price_rules, "{}", spec.symbol);
        changed.price_rules.max_age_ms += 1;
        assert_eq!(changed.price_rules().max_age_ms, spec.price_rules.max_age_ms + 1, "{}", spec.symbol);
        assert_eq!(*changed.schedule(), spec.schedule, "{}", spec.symbol);
        let decoded = LazySpec::new(spec.clone());
        assert_eq!((decoded.knock_out(), decoded.derived_mark()), (spec.knock_out, spec.derived_mark()));
    }
}

#[test]
fn json_that_is_not_a_spec_s_alone_gives_the_spec_s_own_members_or_ends_the_step() {
    use crate::tracked::Missing;
    let h = Harness::new();
    let spec = (*h.engine.markets[&BTC].spec).clone();
    let btc = serde_json::to_string(&spec).expect("a spec encodes");
    let caught = |json: &str, read: &dyn Fn(&LazySpec)| {
        let lazy = encoded(json, QuoteCurrency::Usd);
        let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(&lazy))).expect_err("it ends");
        payload.downcast_ref::<Missing>().copied()
    };
    // JSON with no `min_order_notional`, which every spec writes, ends the step at every member, as decoding the whole
    // spec does.
    let none = r#"{"id":1}"#;
    assert_eq!(caught(none, &|lazy| _ = lazy.schedule()), Some(Missing::Value));
    assert_eq!(caught(none, &|lazy| _ = lazy.knock_out()), Some(Missing::Value));
    assert_eq!(caught(none, &|lazy| _ = lazy.binary()), Some(Missing::Value));
    // A witness may split the market's JSON at a quotes source named `quotes` that comes after the spec. The spec's
    // JSON then continues into its quotes. The pass over the members stops before the quotes, so each member read is
    // the spec's own.
    let run_on = format!(r#"{btc},"quotes":{{"v":{{"source":"v","mid":"1","ts":0}}"#);
    let lazy = encoded(&run_on, QuoteCurrency::Usd);
    assert_eq!((lazy.schedule(), lazy.price_rules()), (&spec.schedule, &spec.price_rules));
    assert_eq!((lazy.spread_tiers(), lazy.financing()), (spec.spread_tiers.as_slice(), &spec.financing));
    assert_eq!((lazy.contracts(), lazy.knock_out()), (spec.contracts.as_slice(), spec.knock_out));
    assert_eq!((lazy.guaranteed_stop(), lazy.option()), (spec.guaranteed_stop, spec.option.as_ref()));
    assert_eq!(lazy.derived_mark(), spec.derived_mark());
    assert_eq!((lazy.binary_underlying(), lazy.binary()), (None, None));
    assert_eq!((lazy.id(), lazy.asset_class(), lazy.is_plain()), (spec.id, spec.asset_class, spec.is_plain()));
    assert_eq!((lazy.max_slippage_bps(), lazy.min_order_notional()), (spec.max_slippage_bps, spec.min_order_notional));
    assert_eq!(
        (lazy.markout_floor_bps(), lazy.weekend_margin_bps()),
        (spec.markout_floor_bps, spec.weekend_margin_bps)
    );
    assert_eq!(lazy.min_level_distance_bps(), spec.min_level_distance_bps);
    assert!(!lazy.is_decoded(), "each member reads from its JSON alone");
    assert_eq!(caught(&run_on, &|lazy| _ = lazy.symbol.len()), Some(Missing::Value), "a whole decode ends the step");
}

// ── Helpers ──

/// `json`, a spec's encoding, as a witness gives it.
fn encoded(json: &str, quote_currency: QuoteCurrency) -> LazySpec {
    LazySpec::encoded(json.as_bytes().to_vec().into(), 0..json.len(), quote_currency)
}
