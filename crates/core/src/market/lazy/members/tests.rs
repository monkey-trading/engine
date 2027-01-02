use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use chrono::DateTime;

use super::*;
use crate::binary::BinarySpec;
use crate::common::{BTC, Harness, guaranteed};
use crate::futures::FuturesContract;
use crate::knock_out::{KnockOutDirection, KnockOutSpec};
use crate::market::{LazySpec, ListedSource, MarketSpec};
use crate::options::{OptionKind, OptionSpec};
use crate::tracked::Missing;
use crate::types::MarketId;

/// The text that opens the quotes, which the market's JSON writes after the spec.
const QUOTES: &[u8] = b",\"quotes\":";

#[test]
fn the_pass_finds_every_member_that_decoding_finds_but_the_sources() {
    for spec in specs() {
        let json = serde_json::to_vec(&spec).expect("a spec encodes");
        let index = Index::of(&json).unwrap_or_else(|| panic!("{}: the pass walks its JSON", spec.symbol));
        let decoded: BTreeMap<String, serde_json::Value> = serde_json::from_slice(&json).expect("an object");
        let found: BTreeMap<String, serde_json::Value> = (index.members.iter())
            .map(|(name, value)| {
                let name = String::from_utf8(json[name.clone()].to_vec()).expect("a name");
                (name, serde_json::from_slice(&json[value.clone()]).expect("a value"))
            })
            .collect();
        let before_sources: BTreeMap<String, serde_json::Value> =
            decoded.into_iter().filter(|(name, _)| name.as_bytes() != SOURCES).collect();
        assert_eq!(found, before_sources, "{}", spec.symbol);
        assert!(index.members.windows(2).all(|pair| pair[0].1.end < pair[1].0.start), "{}: in order", spec.symbol);
    }
}

#[test]
fn every_member_read_through_the_pass_is_the_spec_s() {
    for spec in specs() {
        let json = serde_json::to_vec(&spec).expect("a spec encodes");
        let index = Index::of(&json).expect("the pass walks the JSON");
        let symbol = &spec.symbol;
        assert_eq!(index.required(&json, "schedule").as_ref(), Some(&spec.schedule), "{symbol}");
        assert_eq!(index.required(&json, "margin_tiers").as_ref(), Some(&spec.margin_tiers), "{symbol}");
        assert_eq!(index.required(&json, "house_cap_bps"), Some(spec.house_cap_bps), "{symbol}");
        let floor: Option<crate::Fixed> = index.decode(&json, "house_cap_floor").expect("decodes");
        assert_eq!(floor.unwrap_or_default(), spec.house_cap_floor, "{symbol}");
        assert_eq!(index.required(&json, "price_rules").as_ref(), Some(&spec.price_rules), "{symbol}");
        assert_eq!(index.required(&json, "spread_tiers").as_ref(), Some(&spec.spread_tiers), "{symbol}");
        assert_eq!(index.required(&json, "financing").as_ref(), Some(&spec.financing), "{symbol}");
        let contracts: Option<Vec<FuturesContract>> = index.decode(&json, "contracts").expect("decodes");
        assert_eq!(contracts.unwrap_or_default(), spec.contracts, "{symbol}");
        assert_eq!(index.decode(&json, "knock_out"), Some(spec.knock_out), "{symbol}");
        assert_eq!(index.decode(&json, "guaranteed_stop"), Some(spec.guaranteed_stop), "{symbol}");
        assert_eq!(index.decode(&json, "option"), Some(spec.option.clone()), "{symbol}");
        assert_eq!(index.decode(&json, "binary"), Some(spec.binary.clone()), "{symbol}");
        assert_eq!(index.get(&json, "sources"), None, "{symbol}: the pass stops at the sources");
    }
}

#[test]
fn market_spec_writes_its_sources_last() {
    // The pass stops at the sources, so every other member must come before them. `every_member` sets every field to a
    // value that the encoder writes, so its JSON must name every field that `MarketSpec` declares, in that order, and
    // the sources last. A field added to `MarketSpec` after its sources, or one that `every_member` leaves unset, fails
    // this test.
    let json = serde_json::to_vec(&every_member()).expect("a spec encodes");
    let mut names = Vec::new();
    let mut deserializer = serde_json::Deserializer::from_slice(&json);
    serde::Deserializer::deserialize_map(&mut deserializer, Names(&mut names)).expect("an object");
    assert_eq!(names, declared_fields(), "the JSON writes every field in order");
    assert_eq!(names.last().map(String::as_str), Some("sources"), "{names:?}");
    let index = Index::of(&json).expect("the pass walks the JSON");
    assert_eq!(index.members.len(), names.len() - 1, "the pass finds every member before the sources");
}

#[test]
fn strings_that_hold_escapes_brackets_and_commas_end_where_decoding_ends_them() {
    let btc = (*Harness::new().engine.markets[&BTC].spec).clone();
    for symbol in [r#"a"b"#, r"a\", r#"a\"},{"x":["#, "a,\"b\":1}", "é\u{7}\n"] {
        let spec = MarketSpec { symbol: symbol.into(), ..btc.clone() };
        let json = serde_json::to_vec(&spec).expect("a spec encodes");
        let index = Index::of(&json).expect("the pass walks the JSON");
        assert_eq!(index.required::<String>(&json, "symbol").as_deref(), Some(symbol));
        assert_eq!(index.required(&json, "schedule").as_ref(), Some(&spec.schedule), "{symbol}");
        assert_eq!(index.required(&json, "financing").as_ref(), Some(&spec.financing), "{symbol}");
    }
}

#[test]
fn json_short_of_the_spec_s_sources_gives_no_index() {
    // JSON that ends inside the sources gives the members before them, as the whole spec does, once it ends with a
    // closing brace. JSON that ends before the sources gives none.
    for spec in specs() {
        let json = serde_json::to_vec(&spec).expect("a spec encodes");
        let whole = Index::of(&json).expect("the pass walks the JSON");
        let key = br#","sources":"#;
        let sources = json.windows(key.len()).position(|window| window == key);
        for cut in 0..json.len() {
            let index = Index::of(&json[..cut]);
            let in_sources = sources.is_some_and(|at| cut >= at + key.len()) && json[cut - 1] == b'}';
            assert_eq!(index, in_sources.then(|| whole.clone()), "{} cut at {cut}", spec.symbol);
        }
    }
}

#[test]
fn json_that_is_no_spec_s_gives_no_index_or_no_member() {
    for json in [&b""[..], b"[]", b"{", b"}", br#"{"a"}"#, br#"{"a":}"#, br#"{"a":1,}"#, br#"{"a":1"b":2}"#] {
        assert_eq!(Index::of(json), None, "{}", String::from_utf8_lossy(json));
    }
    assert_eq!(Index::of(b"{}"), Some(Index::default()));
    let index = Index::of(br#"{"schedule":1}"#).expect("an object");
    assert_eq!(index.required::<crate::session::Schedule>(br#"{"schedule":1}"#, "schedule"), None);
    let scalars = br#"{"a":12345,"b":true,"c":null,"d":"x"}"#;
    let index = Index::of(scalars).expect("an object");
    let values: Vec<&[u8]> =
        ["a", "b", "c", "d"].iter().map(|name| &scalars[index.get(scalars, name).unwrap()]).collect();
    assert_eq!(values, [&b"12345"[..], b"true", b"null", br#""x""#]);
}

#[test]
fn contracts_a_source_maps_by_a_member_s_name_stand_in_for_no_member() {
    // A source's map of contract codes is the only place where a spec's JSON contains keys that are not field names.
    // In protocol version `V122` and later, a listing may use any contract code.
    let named = [
        "binary",
        "financing",
        "house_cap_bps",
        "house_cap_floor",
        "knock_out",
        "margin_tiers",
        "min_order_notional",
        "option",
        "price_rules",
        "schedule",
        "sources",
    ];
    let with_quotes: Vec<&str> = named.iter().copied().chain(["quotes"]).collect();
    for codes in [&named[..], &with_quotes[..]] {
        let spec = mapping(codes);
        let json = serde_json::to_vec(&spec).expect("a spec encodes");
        // Each accessor returns the spec's own member. The pass stops at the sources, so it finds none of the codes.
        let lazy = LazySpec::encoded(json.clone().into(), 0..json.len(), spec.quote_currency);
        assert_eq!((lazy.schedule(), lazy.price_rules()), (&spec.schedule, &spec.price_rules));
        assert_eq!((lazy.margin_tiers(), lazy.house_cap_bps()), (&spec.margin_tiers[..], spec.house_cap_bps));
        assert_eq!(lazy.house_cap_floor(), spec.house_cap_floor);
        assert_eq!((lazy.contracts(), lazy.knock_out()), (spec.contracts.as_slice(), None));
        assert_eq!((lazy.derived_mark(), lazy.binary_underlying(), lazy.binary()), (false, None, None));
        assert_eq!(lazy.is_binary(), Some(false));
        assert!(!lazy.is_decoded(), "no read decodes the whole spec");
        let Some(at) = json.windows(QUOTES.len()).position(|window| window == QUOTES) else {
            assert!(!codes.contains(&"quotes"), "a source maps a contract named quotes");
            continue;
        };
        // A witness may split the JSON at the source's `,"quotes":`. The JSON cut there ends in a symbol, so the pass
        // cannot walk it. Every accessor then ends the step, in the same way that decoding the whole spec ends it.
        assert_eq!(Index::of(&json[..at]), None, "the JSON cut there ends in a symbol");
        let cut = || LazySpec::encoded(json[..at].to_vec().into(), 0..at, spec.quote_currency);
        assert_eq!(cut().is_binary(), None, "JSON cut there is no spec");
        let ends = |read: &dyn Fn(&LazySpec)| {
            let lazy = cut();
            let ended = catch_unwind(AssertUnwindSafe(|| read(&lazy))).expect_err("ends");
            assert_eq!(ended.downcast_ref::<Missing>(), Some(&Missing::Value));
        };
        ends(&|lazy| _ = lazy.schedule());
        ends(&|lazy| _ = lazy.price_rules());
        ends(&|lazy| _ = lazy.margin_tiers());
        ends(&|lazy| _ = lazy.house_cap_bps());
        ends(&|lazy| _ = lazy.house_cap_floor());
        ends(&|lazy| _ = lazy.spread_tiers());
        ends(&|lazy| _ = lazy.financing());
        ends(&|lazy| _ = lazy.contracts());
        ends(&|lazy| _ = lazy.knock_out());
        ends(&|lazy| _ = lazy.guaranteed_stop());
        ends(&|lazy| _ = lazy.option());
        ends(&|lazy| _ = lazy.derived_mark());
        ends(&|lazy| _ = lazy.binary_underlying());
        ends(&|lazy| _ = lazy.binary());
        ends(&|lazy| _ = lazy.id());
        ends(&|lazy| _ = lazy.asset_class());
        ends(&|lazy| _ = lazy.max_slippage_bps());
        ends(&|lazy| _ = lazy.min_order_notional());
        ends(&|lazy| _ = lazy.markout_floor_bps());
        ends(&|lazy| _ = lazy.weekend_margin_bps());
        ends(&|lazy| _ = lazy.min_level_distance_bps());
        ends(&|lazy| _ = lazy.is_plain());
    }
}

#[test]
fn json_running_on_into_the_quotes_gives_the_spec_s_own_members() {
    // A witness may split the market's JSON at a quotes source named `quotes` that comes after the spec. The spec's
    // JSON then continues into the quotes up to that source. The market's checks cannot rule this out. The pass stops
    // at the spec's sources or its closing brace, before the quotes, so quotes sources named after members are not
    // read as those members.
    for spec in specs() {
        let json = serde_json::to_string(&spec).expect("a spec encodes");
        let quote = r#"{"source":"v","mid":"1","ts":0}"#;
        let sources =
            ["venue", "financing", "knock_out", "option", "binary", "min_order_notional", "weekend_margin_bps"];
        for source in sources.into_iter().chain(["markout_floor_bps", "min_level_distance_bps", "asset_class"]) {
            let run_on = format!(r#"{json},"quotes":{{"{source}":{quote}"#);
            let bytes = run_on.as_bytes();
            let read = LazySpec::encoded(bytes.to_vec().into(), 0..bytes.len(), spec.quote_currency);
            assert_eq!((read.schedule(), read.price_rules()), (&spec.schedule, &spec.price_rules), "{}", spec.symbol);
            assert_eq!((read.spread_tiers(), read.financing()), (&spec.spread_tiers[..], &spec.financing));
            assert_eq!((read.margin_tiers(), read.house_cap_bps()), (&spec.margin_tiers[..], spec.house_cap_bps));
            assert_eq!((read.house_cap_floor(), read.contracts()), (spec.house_cap_floor, &spec.contracts[..]));
            assert_eq!((read.knock_out(), read.guaranteed_stop()), (spec.knock_out, spec.guaranteed_stop));
            assert_eq!((read.option(), read.derived_mark()), (spec.option.as_ref(), spec.derived_mark()));
            assert_eq!(read.binary(), spec.binary.as_ref(), "{}", spec.symbol);
            let underlying = spec.binary.as_ref().map(|binary| binary.underlying);
            assert_eq!((read.binary_underlying(), read.is_binary()), (underlying, Some(spec.binary.is_some())));
            assert_eq!((read.id(), read.asset_class(), read.is_plain()), (spec.id, spec.asset_class, spec.is_plain()));
            assert_eq!(
                (read.max_slippage_bps(), read.min_order_notional()),
                (spec.max_slippage_bps, spec.min_order_notional)
            );
            assert_eq!(
                (read.markout_floor_bps(), read.weekend_margin_bps()),
                (spec.markout_floor_bps, spec.weekend_margin_bps)
            );
            assert_eq!(read.min_level_distance_bps(), spec.min_level_distance_bps, "{}", spec.symbol);
            assert!(!read.is_decoded(), "{}: no read decodes the whole spec", spec.symbol);
            // Decoding the whole spec from such JSON ends the step.
            let ended = catch_unwind(AssertUnwindSafe(|| _ = read.symbol.len())).expect_err("ends");
            assert_eq!(ended.downcast_ref::<Missing>(), Some(&Missing::Value), "{}", spec.symbol);
        }
    }
}

#[test]
fn restricted_members_written_into_the_json_are_what_encoding_the_changed_spec_gives() {
    let banded = |bps: &[i64]| -> Vec<crate::market::Tier> {
        let last = bps.len() - 1;
        let up_to = |n: usize| (n < last).then(|| crate::Fixed::from_int(1_000 * (n as i64 + 1)));
        bps.iter().enumerate().map(|(n, bps)| crate::market::Tier { up_to: up_to(n), bps: *bps }).collect()
    };
    let floors = [crate::Fixed::ZERO, crate::Fixed::from_int(7), crate::Fixed::from_raw(1)];
    let writes: Vec<(Vec<crate::market::Tier>, i64, crate::Fixed)> = floors
        .iter()
        .flat_map(|floor| [(banded(&[100]), 0, *floor), (banded(&[100, 200, 300]), 12_345, *floor)])
        .collect();
    let quote = r#"{"source":"v","mid":"1","ts":0}"#;
    let mut written = 0;
    for spec in
        specs().into_iter().flat_map(|spec| floors.map(|floor| MarketSpec { house_cap_floor: floor, ..spec.clone() }))
    {
        let json = serde_json::to_string(&spec).expect("a spec encodes");
        let run_on = format!(r#"{json},"quotes":{{"binary":{quote}"#);
        for (tiers, cap, floor) in &writes {
            let changed = MarketSpec {
                margin_tiers: tiers.clone(),
                house_cap_bps: *cap,
                house_cap_floor: *floor,
                ..spec.clone()
            };
            let expected = serde_json::to_string(&changed).expect("a spec encodes");
            for (given, suffix) in [(&json, ""), (&run_on, &run_on[json.len()..])] {
                let mut lazy = LazySpec::encoded(given.as_bytes().to_vec().into(), 0..given.len(), spec.quote_currency);
                lazy.write_restricted(tiers, *cap, *floor);
                assert!(!lazy.is_decoded(), "{}: the write decodes nothing", spec.symbol);
                let out = String::from_utf8(lazy.json().expect("still encoded").to_vec()).expect("text");
                assert_eq!(out, format!("{expected}{suffix}"), "{}", spec.symbol);
                assert_eq!((lazy.margin_tiers(), lazy.house_cap_bps()), (&tiers[..], *cap), "{}", spec.symbol);
                assert_eq!((lazy.house_cap_floor(), lazy.schedule()), (*floor, &spec.schedule), "{}", spec.symbol);
                assert_eq!(lazy.knock_out(), spec.knock_out, "{}: the members after the write read", spec.symbol);
                written += 1;
            }
        }
    }
    assert!(written > 100, "{written} writes");
}

#[test]
fn restricted_members_of_json_the_pass_cannot_walk_are_written_by_decoding() {
    // JSON cut at a source's `,"quotes":` ends in a symbol. The write decodes it, which ends the step.
    let spec = mapping(&["quotes"]);
    let json = serde_json::to_vec(&spec).expect("a spec encodes");
    let at = json.windows(QUOTES.len()).position(|window| window == QUOTES).expect("the source's quotes");
    let mut lazy = LazySpec::encoded(json[..at].to_vec().into(), 0..at, spec.quote_currency);
    let ended = catch_unwind(AssertUnwindSafe(|| lazy.write_restricted(&spec.margin_tiers, 1, crate::Fixed::ZERO)));
    assert_eq!(ended.expect_err("ends").downcast_ref::<Missing>(), Some(&Missing::Value));
    // A decoded spec takes the write as a change.
    let mut decoded = LazySpec::new(spec.clone());
    decoded.write_restricted(&spec.margin_tiers, 1, crate::Fixed::from_int(2));
    assert_eq!((decoded.house_cap_bps, decoded.house_cap_floor), (1, crate::Fixed::from_int(2)));
    assert_eq!(decoded.json(), None);
}

#[test]
fn a_binary_s_underlying_reads_from_the_binary_s_own_members() {
    let spec = MarketSpec { sources: Vec::new(), ..every_member() };
    let json = serde_json::to_vec(&spec).expect("a spec encodes");
    let lazy = LazySpec::encoded(json.clone().into(), 0..json.len(), spec.quote_currency);
    assert_eq!(lazy.binary_underlying(), Some(BTC));
    assert!(!lazy.is_decoded());
    let index = Index::of(&json).expect("the pass walks the JSON");
    let binary = &json[index.get(&json, "binary").expect("a binary")];
    let members = Index::of(binary).expect("the binary is an object");
    assert_eq!(members.required::<MarketId>(binary, "underlying"), Some(BTC));
}

// ── Helpers ──

/// Collects the names of an object's members in the order its JSON writes them.
struct Names<'a>(&'a mut Vec<String>);

impl<'de> serde::de::Visitor<'de> for Names<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an object")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(name) = map.next_key::<String>()? {
            self.0.push(name);
            map.next_value::<serde::de::IgnoredAny>()?;
        }
        Ok(())
    }
}

/// Returns the fields that `MarketSpec` declares, in their order, as its derived `Deserialize` names them.
fn declared_fields() -> Vec<String> {
    use serde::de::value::Error as Failed;
    use serde::de::{Error, Visitor};
    /// Records the field names that a struct's `Deserialize` passes, and decodes nothing.
    struct Fields(Vec<String>);
    impl<'de> serde::Deserializer<'de> for &mut Fields {
        type Error = Failed;
        fn deserialize_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            fields: &'static [&'static str],
            _: V,
        ) -> Result<V::Value, Failed> {
            self.0 = fields.iter().map(|field| (*field).to_owned()).collect();
            Err(Failed::custom("the fields are recorded"))
        }
        fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Failed> {
            Err(Failed::custom("a struct is expected"))
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option unit
            unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any
        }
    }
    let mut fields = Fields(Vec::new());
    let _ = <MarketSpec as serde::Deserialize>::deserialize(&mut fields);
    assert!(!fields.0.is_empty(), "MarketSpec decodes as a struct");
    fields.0
}

/// Returns the harness's specs and these variants of BTC:
/// - a futures market, a knock-out market and an option series;
/// - a market that offers guaranteed stops;
/// - a binary, and a spec that writes every member that a binary's spec can write.
fn specs() -> Vec<MarketSpec> {
    let h = Harness::new();
    let mut specs: Vec<MarketSpec> = h.engine.markets.values().map(|market| (*market.spec).clone()).collect();
    let btc = specs.iter().find(|spec| spec.id == BTC).expect("BTC is listed").clone();
    let contracts = vec![contract("BTCZ6", 1_700_000_000), contract("BTCH7", 1_708_000_000)];
    specs.push(MarketSpec { id: 899, symbol: "BTC-F".into(), contracts, ..btc.clone() });
    let knock_out = KnockOutSpec { direction: KnockOutDirection::Bear, underlying: BTC };
    specs.push(MarketSpec { id: 900, symbol: "BTC-BEAR".into(), knock_out: Some(knock_out), ..btc.clone() });
    specs.push(MarketSpec { id: 901, symbol: "BTC-C".into(), option: Some(option()), ..btc.clone() });
    specs.push(MarketSpec {
        id: 905,
        symbol: "BTC-G".into(),
        guaranteed_stop: Some(guaranteed::SPEC_V102),
        ..btc.clone()
    });
    specs.push(MarketSpec { id: 902, symbol: "BTC-B".into(), binary: Some(binary()), ..btc });
    // A binary's spec lists no sources, so its binary is its last member.
    specs.push(MarketSpec { sources: Vec::new(), ..every_member() });
    specs.push(every_member());
    specs
}

/// Returns BTC with every member of its spec written, including a quote currency other than USD and sources, which a
/// binary's spec never lists.
fn every_member() -> MarketSpec {
    let h = Harness::new();
    let btc = (*h.engine.markets[&BTC].spec).clone();
    MarketSpec {
        id: 903,
        quote_currency: crate::market::QuoteCurrency::Eur { fx_market: BTC },
        house_cap_floor: crate::Fixed::from_int(1),
        contracts: vec![contract("BTCZ6", 1_700_000_000)],
        markout_floor_bps: Some(crate::Fixed::from_int(1)),
        weekend_margin_bps: 100,
        min_level_distance_bps: Some(30),
        guaranteed_stop: Some(guaranteed::SPEC),
        knock_out: Some(KnockOutSpec { direction: KnockOutDirection::Bull, underlying: BTC }),
        option: Some(option()),
        binary: Some(binary()),
        sources: vec![ListedSource { name: "venue".into(), product: "BTC".into(), contracts: Default::default() }],
        ..btc
    }
}

/// Returns BTC as a futures market with a contract `A1` and then contracts with the codes `codes`. One source maps
/// every contract to a symbol.
fn mapping(codes: &[&str]) -> MarketSpec {
    let h = Harness::new();
    let btc = (*h.engine.markets[&BTC].spec).clone();
    let codes: Vec<&str> = std::iter::once("A1").chain(codes.iter().copied()).collect();
    let contracts = codes.iter().zip(0..).map(|(code, n)| contract(code, 1_700_000_000 + n * 86_400)).collect();
    let symbols = codes.iter().map(|code| ((*code).to_owned(), format!("X{code}"))).collect();
    let source = ListedSource { name: "venue".into(), product: "BTC".into(), contracts: symbols };
    MarketSpec { id: 904, symbol: "BTC-F".into(), contracts, sources: vec![source], ..btc }
}

/// Returns a futures contract `name` that the market rolls onto at `at` seconds.
fn contract(name: &str, at: i64) -> FuturesContract {
    FuturesContract { contract: name.into(), from: DateTime::from_timestamp(at, 0).expect("a time") }
}

/// Returns a call on BTC.
fn option() -> OptionSpec {
    let expiry = DateTime::from_timestamp(1_900_000_000, 0).expect("a time");
    OptionSpec { underlying: BTC, kind: OptionKind::Call, strike: crate::Fixed::from_int(90), expiry }
}

/// Returns a binary on BTC.
fn binary() -> BinarySpec {
    let terms = crate::common::binaries::params().underlyings[0].expiries[0].clone();
    BinarySpec {
        underlying: BTC,
        kind: terms.kind,
        strike: crate::Fixed::from_int(100),
        expiry_ms: 0,
        terms: Box::new(terms),
        model: 0,
    }
}
