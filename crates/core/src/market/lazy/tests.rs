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

// ── Helpers ──

/// `json`, a spec's encoding, as a witness gives it.
fn encoded(json: &str, quote_currency: QuoteCurrency) -> LazySpec {
    LazySpec::encoded(json.as_bytes().into(), 0..json.len(), quote_currency)
}
