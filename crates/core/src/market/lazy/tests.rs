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
    LazySpec::encoded(json.as_bytes().into(), quote_currency)
}
