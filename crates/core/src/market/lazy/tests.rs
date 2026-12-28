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

// ── Helpers ──

/// `json`, a spec's encoding, as a witness gives it.
fn encoded(json: &str, quote_currency: QuoteCurrency) -> LazySpec {
    LazySpec::encoded(json.as_bytes().into(), 0..json.len(), quote_currency)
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
        assert_eq!(lazy.is_binary(), spec.binary.is_some(), "{}", spec.symbol);
        assert_eq!(lazy.is_decoded(), false, "{}: whether it names a binary reads its JSON's end", spec.symbol);
        assert_eq!(LazySpec::new(spec.clone()).is_binary(), spec.binary.is_some());
    }
}

#[test]
fn a_binary_member_of_something_the_spec_holds_is_not_the_specs_own() {
    // A spec whose JSON ends with a member named `binary` one object down: its end closes two objects.
    assert_eq!(ends_with_binary(br#"{"a":1,"option":{"b":2,"binary":{"x":1}}}"#), None);
    assert_eq!(ends_with_binary(br#"{"a":1}"#), Some(false));
}
