use super::*;
use crate::common::{BTC, Harness};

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
        assert!(!lazy.is_decoded(), "{}: whether it names a binary reads its JSON's end", spec.symbol);
        assert_eq!(LazySpec::new(spec.clone()).is_binary(), Some(spec.binary.is_some()));
    }
}

#[test]
fn a_listings_sources_leave_whether_it_names_a_binary_read_as_from_the_spec() {
    // From `V122` a listing names its sources, after its binary, which names none, so a binary's JSON still ends with
    // its binary. A spec with sources and no binary has no binary member, unless a source maps a contract named
    // `binary`, whose end then says nothing, so the spec decodes.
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
    assert_eq!(ends_with_binary(json.as_bytes()), None, "a contract named `binary` leaves the end saying nothing");
    assert_eq!(encoded(&json, keyed.quote_currency).is_binary(), Some(false));
}

#[test]
fn a_binary_member_of_something_the_spec_holds_is_not_the_specs_own() {
    // A spec whose JSON ends with a binary's JSON one object down: only its end, closing two objects, refuses it.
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
    let nested = format!(r#"{{"a":1,"option":{{"b":2,"binary":{strike}}}}}"#);
    assert_eq!(ends_with_binary(nested.as_bytes()), None);
    assert_eq!(ends_with_binary(format!(r#"{{"a":1,"binary":{strike}}}"#).as_bytes()), Some(true));
    assert_eq!(ends_with_binary(br#"{"a":1}"#), Some(false));
}

#[test]
fn json_whose_end_says_nothing_and_that_is_no_specs_is_neither_binary_nor_not() {
    // A forged witness's JSON, which the step then refuses as no spec, with no panic reading it.
    for json in [r#"{"a":1,"binary":{"x":1}}"#, r#"{"a":1,"binary":{"model":0}}"#] {
        assert_eq!(ends_with_binary(json.as_bytes()), None, "{json}: its end does not say");
        let lazy = encoded(json, QuoteCurrency::Usd);
        assert_eq!(lazy.is_binary(), None, "{json}");
        assert!(!lazy.is_decoded(), "{json}");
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
    specs.push(MarketSpec { id: 901, binary: Some(binary), ..btc });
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
    // JSON with no anchor ends the step at every member, as decoding the whole spec does.
    let none = r#"{"id":1}"#;
    assert_eq!(caught(none, &|lazy| _ = lazy.schedule()), Some(Missing::Value));
    assert_eq!(caught(none, &|lazy| _ = lazy.knock_out()), Some(Missing::Value));
    assert_eq!(caught(none, &|lazy| _ = lazy.binary()), Some(Missing::Value));
    // A witness may split the market's JSON at a quotes source named `quotes` that comes after the spec. The spec's
    // JSON then continues into its quotes. A member read forward stops before the quotes, so it is the spec's own. The
    // binary, read from the JSON's end, ends the step.
    let run_on = format!(r#"{btc},"quotes":{{"v":{{"source":"v","mid":"1","ts":0}}"#);
    let lazy = encoded(&run_on, QuoteCurrency::Usd);
    assert_eq!((lazy.schedule(), lazy.price_rules()), (&spec.schedule, &spec.price_rules));
    assert_eq!((lazy.spread_tiers(), lazy.financing()), (spec.spread_tiers.as_slice(), &spec.financing));
    assert_eq!((lazy.contracts(), lazy.knock_out()), (spec.contracts.as_slice(), spec.knock_out));
    assert_eq!((lazy.guaranteed_stop(), lazy.option()), (spec.guaranteed_stop, spec.option.as_ref()));
    assert_eq!(lazy.derived_mark(), spec.derived_mark());
    assert!(!lazy.is_decoded(), "each member reads from its JSON alone");
    assert_eq!(caught(&run_on, &|lazy| _ = lazy.symbol.len()), Some(Missing::Value), "a whole decode ends the step");
    assert_eq!(caught(&run_on, &|lazy| _ = lazy.binary_underlying()), Some(Missing::Value));
    assert_eq!(caught(&run_on, &|lazy| _ = lazy.binary()), Some(Missing::Value));
}

// ── Helpers ──

/// `json`, a spec's encoding, as a witness gives it.
fn encoded(json: &str, quote_currency: QuoteCurrency) -> LazySpec {
    LazySpec::encoded(json.as_bytes().into(), 0..json.len(), quote_currency)
}
