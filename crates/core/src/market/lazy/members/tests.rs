use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use chrono::DateTime;

use super::*;
use crate::binary::BinarySpec;
use crate::common::{BTC, Harness, guaranteed};
use crate::futures::FuturesContract;
use crate::guaranteed_stop::GuaranteedStopSpec;
use crate::knock_out::{KnockOutDirection, KnockOutSpec};
use crate::market::{LazySpec, ListedSource, MarketSpec};
use crate::options::{OptionKind, OptionSpec};
use crate::tracked::Missing;
use crate::types::MarketId;

#[test]
fn every_member_read_from_a_spec_s_json_is_the_spec_s() {
    for spec in specs() {
        let json = serde_json::to_vec(&spec).expect("a spec encodes");
        let anchor = super::anchor(&json).unwrap_or_else(|| panic!("{}: its JSON holds its anchor", spec.symbol));
        assert!(alone(&json), "{}: its JSON is its alone", spec.symbol);
        assert_eq!(first(&json, "schedule").as_ref(), Some(&spec.schedule), "{}", spec.symbol);
        assert_eq!(first(&json, "margin_tiers").as_ref(), Some(&spec.margin_tiers), "{}", spec.symbol);
        assert_eq!(first(&json, "house_cap_bps"), Some(spec.house_cap_bps), "{}", spec.symbol);
        let floor = match last::<crate::Fixed>(&json, anchor, "house_cap_floor") {
            Read::Found(floor) => floor,
            Read::Absent(_) => crate::Fixed::ZERO,
            Read::Unread => panic!("{}: its house cap floor reads", spec.symbol),
        };
        assert_eq!(floor, spec.house_cap_floor, "{}", spec.symbol);
        assert_eq!(first(&json, "price_rules").as_ref(), Some(&spec.price_rules), "{}", spec.symbol);
        assert_eq!(first(&json, "spread_tiers").as_ref(), Some(&spec.spread_tiers), "{}", spec.symbol);
        assert_eq!(first(&json, "financing").as_ref(), Some(&spec.financing), "{}", spec.symbol);
        let contracts = match last::<Vec<FuturesContract>>(&json, anchor, "contracts") {
            Read::Found(contracts) => contracts,
            Read::Absent(_) => Vec::new(),
            Read::Unread => panic!("{}: its contracts read", spec.symbol),
        };
        assert_eq!(contracts, spec.contracts, "{}", spec.symbol);
        let knock_out = last::<KnockOutSpec>(&json, anchor, "knock_out");
        assert_eq!(
            knock_out,
            spec.knock_out.map_or_else(|| absent(&spec, "knock_out"), Read::Found),
            "{}",
            spec.symbol
        );
        let stop = last::<GuaranteedStopSpec>(&json, anchor, "guaranteed_stop");
        let no_stop = || absent(&spec, "guaranteed_stop");
        assert_eq!(stop, spec.guaranteed_stop.map_or_else(no_stop, Read::Found), "{}", spec.symbol);
        let option = last::<IgnoredAny>(&json, anchor, "option");
        assert_eq!(matches!(option, Read::Found(_)), spec.option.is_some(), "{}", spec.symbol);
        let binary = binary_member(&json, anchor).map(<[u8]>::to_vec);
        assert_eq!(binary, spec.binary.as_ref().map(|binary| serde_json::to_vec(binary).unwrap()), "{}", spec.symbol);
        let underlying: Option<MarketId> = binary_member(&json, anchor).and_then(|binary| first(binary, "underlying"));
        assert_eq!(underlying, spec.binary.as_ref().map(|binary| binary.underlying), "{}", spec.symbol);
    }
}

#[test]
fn the_last_members_are_market_spec_s_in_the_order_it_writes_them() {
    let spec = every_member();
    let json = serde_json::to_string(&spec).expect("a spec encodes");
    let anchor = super::anchor(json.as_bytes()).expect("its JSON holds its anchor");
    let tail = format!("{{{}", &json[anchor + 1..]);
    let named: BTreeMap<String, IgnoredAny> = serde_json::from_str(&tail).expect("the last members are an object");
    assert_eq!(named.len(), LAST.len(), "{tail}");
    let at = |name: &str| tail.find(&format!("\"{name}\":")).unwrap_or_else(|| panic!("{name} is written"));
    assert!(LAST.windows(2).all(|pair| at(pair[0]) < at(pair[1])), "{tail}");
}

#[test]
fn a_read_from_the_anchor_stops_at_a_member_written_after_the_one_it_seeks() {
    let specs = specs();
    let binary = specs.iter().find(|spec| spec.binary.is_some()).expect("a binary");
    let json = serde_json::to_vec(binary).expect("a spec encodes");
    let anchor = super::anchor(&json).expect("its JSON holds its anchor");
    assert_eq!(last::<KnockOutSpec>(&json, anchor, "knock_out"), Read::Absent(Some("binary")));
    assert_eq!(last::<IgnoredAny>(&json, anchor, "option"), Read::Absent(Some("binary")));
    let minimal = br#"{"a":1,"min_order_notional":"1"}"#;
    let anchor = super::anchor(minimal).expect("it holds the anchor");
    assert_eq!(last::<KnockOutSpec>(minimal, anchor, "knock_out"), Read::Absent(None));
    // A member whose value has the wrong type reads as nothing. So does a member that no spec writes.
    let not_one = br#"{"a":1,"min_order_notional":"1","knock_out":{"x":1}}"#;
    assert_eq!(last::<KnockOutSpec>(not_one, super::anchor(not_one).unwrap(), "knock_out"), Read::Unread);
    let unknown = br#"{"a":1,"min_order_notional":"1","b":2,"knock_out":{"direction":"bull","underlying":1}}"#;
    assert_eq!(last::<KnockOutSpec>(unknown, super::anchor(unknown).unwrap(), "knock_out"), Read::Unread);
}

#[test]
fn the_scans_of_a_spec_s_commas_find_what_a_scan_of_every_byte_finds() {
    let every_byte = |json: &[u8], pattern: &[u8]| json.windows(pattern.len()).rposition(|window| window == pattern);
    for spec in specs() {
        let json = serde_json::to_string(&spec).expect("a spec encodes");
        let run_on = format!(r#"{json},"quotes":{{"min_order_notional":{{"source":"v","mid":"1","ts":0}}"#);
        for text in [json.as_str(), run_on.as_str(), "", ",", r#"{"a":",\"binary\":","b":1}"#] {
            let bytes = text.as_bytes();
            for pattern in [ANCHOR, QUOTES, BINARY_MEMBER] {
                assert_eq!(rfind(bytes, pattern), every_byte(bytes, pattern), "{text}");
            }
            let first = bytes.windows(ANCHOR.len()).position(|window| window == ANCHOR);
            assert_eq!(super::anchor(bytes), first.filter(|_| bytes.last() == Some(&b'}')), "{text}");
            assert_eq!(alone(bytes), every_byte(bytes, QUOTES).is_none(), "{text}");
        }
    }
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
        // Each accessor returns the spec's own member. Where the JSON does not show the member, the accessor reads it
        // from the whole spec.
        let lazy = LazySpec::encoded(json.clone().into(), 0..json.len(), spec.quote_currency);
        assert_eq!((lazy.schedule(), lazy.price_rules()), (&spec.schedule, &spec.price_rules));
        assert_eq!((lazy.margin_tiers(), lazy.house_cap_bps()), (&spec.margin_tiers[..], spec.house_cap_bps));
        assert_eq!(lazy.house_cap_floor(), spec.house_cap_floor);
        assert_eq!((lazy.contracts(), lazy.knock_out()), (spec.contracts.as_slice(), None));
        assert_eq!((lazy.derived_mark(), lazy.binary_underlying(), lazy.binary()), (false, None, None));
        let Some(anchor) = super::anchor(&json).filter(|_| alone(&json)) else {
            assert!(codes.contains(&"quotes"), "a spec mapping no contract named quotes is its alone");
            // A witness may split the JSON at the source's `,"quotes":`. The JSON cut there is not the spec alone
            // either. Every accessor then ends the step, in the same way that decoding the whole spec ends it.
            let at = json.windows(QUOTES.len()).position(|window| window == QUOTES).expect("the source's quotes");
            assert_eq!(super::anchor(&json[..at]), None, "the JSON cut there ends in a symbol");
            let cut = || LazySpec::encoded(json[..at].to_vec().into(), 0..at, spec.quote_currency);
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
            continue;
        };
        assert_eq!(&json[anchor..anchor + ANCHOR.len()], ANCHOR);
        assert_eq!(last::<KnockOutSpec>(&json, anchor, "knock_out"), Read::Absent(Some("sources")));
        assert_eq!(last::<IgnoredAny>(&json, anchor, "option"), Read::Absent(Some("sources")));
        let contracts = last::<Vec<FuturesContract>>(&json, anchor, "contracts");
        assert_eq!(contracts, Read::Found(spec.contracts.clone()));
        // The contract named `binary` is found where a binary would be. Its symbol does not decode as a binary.
        let binary = binary_member(&json, anchor).expect("the contract named binary");
        assert_eq!(first::<MarketId>(binary, "underlying"), None);
        assert!(serde_json::from_slice::<BinarySpec>(binary).is_err());
    }
}

#[test]
fn json_running_on_into_the_quotes_gives_the_spec_s_own_members_or_none() {
    // A witness may split the market's JSON at a quotes source named `quotes` that comes after the spec. The spec's
    // JSON then continues into the quotes up to that source. The market's checks cannot rule this out. Quotes sources
    // named after members are not read as those members. A forward read stops before the quotes. A read of the binary,
    // which starts from the JSON's end, ends the step.
    for spec in specs() {
        let json = serde_json::to_string(&spec).expect("a spec encodes");
        let quote = r#"{"source":"v","mid":"1","ts":0}"#;
        for source in ["venue", "financing", "knock_out", "option", "binary", "min_order_notional"] {
            let run_on = format!(r#"{json},"quotes":{{"{source}":{quote}"#);
            let bytes = run_on.as_bytes();
            assert!(!alone(bytes), "{} past a source named {source}", spec.symbol);
            let lazy = || LazySpec::encoded(bytes.to_vec().into(), 0..bytes.len(), spec.quote_currency);
            let read = lazy();
            assert_eq!((read.schedule(), read.price_rules()), (&spec.schedule, &spec.price_rules), "{}", spec.symbol);
            assert_eq!((read.spread_tiers(), read.financing()), (&spec.spread_tiers[..], &spec.financing));
            assert_eq!((read.margin_tiers(), read.house_cap_bps()), (&spec.margin_tiers[..], spec.house_cap_bps));
            assert_eq!((read.house_cap_floor(), read.contracts()), (spec.house_cap_floor, &spec.contracts[..]));
            assert_eq!((read.knock_out(), read.guaranteed_stop()), (spec.knock_out, spec.guaranteed_stop));
            assert_eq!((read.option(), read.derived_mark()), (spec.option.as_ref(), spec.derived_mark()));
            let binary_reads: [fn(&LazySpec); 2] = [|lazy| _ = lazy.binary(), |lazy| _ = lazy.binary_underlying()];
            for binary_read in binary_reads {
                let lazy = lazy();
                let ended = catch_unwind(AssertUnwindSafe(|| binary_read(&lazy))).expect_err("ends");
                assert_eq!(ended.downcast_ref::<Missing>(), Some(&Missing::Value), "{}", spec.symbol);
            }
        }
    }
}

#[test]
fn a_read_from_the_anchor_copies_twice_as_much_only_while_it_runs_past_the_copy() {
    // Contracts that take more than the first copy put the knock-out link past it. Sources that map every contract
    // follow the link.
    let mut spec = every_member();
    spec.contracts = (0..400).map(|n| contract(&format!("C{n:04}"), 1_700_000_000 + n * 86_400)).collect();
    let symbols: BTreeMap<String, String> =
        spec.contracts.iter().map(|contract| (contract.contract.clone(), format!("X{}", contract.contract))).collect();
    let source = |n| ListedSource { name: format!("venue{n}"), product: "BTC".into(), contracts: symbols.clone() };
    spec.sources = (0..4).map(source).collect();
    let json = serde_json::to_vec(&spec).expect("a spec encodes");
    let anchor = super::anchor(&json).expect("its JSON holds its anchor");
    let members = &json[anchor..];
    // The house cap floor follows the anchor, so the first copy holds it.
    let floor = copying::<crate::Fixed>(&json, anchor, "house_cap_floor");
    assert_eq!(floor, (Read::Found(spec.house_cap_floor), FIRST_COPY));
    // The read of the knock-out link parses up to the key after it. Its last copy holds that key, and half of that
    // copy does not.
    let next = br#","option""#;
    let parsed = members.windows(next.len()).position(|window| window == next).expect("an option") + next.len();
    assert!(parsed > 2 * FIRST_COPY, "the link lies past two copies");
    let (link, copied) = copying::<KnockOutSpec>(&json, anchor, "knock_out");
    assert_eq!(link, Read::Found(spec.knock_out.expect("a link")));
    assert!(copied >= parsed && copied / 2 < parsed, "{copied} bytes copied to parse {parsed}");
    assert!(copied < members.len(), "the copy leaves out part of the sources");
    // JSON cut inside the contracts reads as nothing, however far the copies go.
    let cut = &json[..anchor + FIRST_COPY + 10];
    assert_eq!(last::<KnockOutSpec>(cut, anchor, "knock_out"), Read::Unread);
}

#[test]
fn a_number_cut_at_the_copy_s_end_is_read_whole() {
    // A long contract name puts the first digit of a number at the first copy's last byte. That digit alone also
    // parses as a number, so the read takes a value only once the key after it is in the copy too.
    let mut spec = every_member();
    spec.weekend_margin_bps = 12_345;
    let key = br#""weekend_margin_bps":"#;
    let digit = |spec: &MarketSpec| {
        let json = serde_json::to_vec(spec).expect("a spec encodes");
        let anchor = super::anchor(&json).expect("its JSON holds its anchor");
        let at = json[anchor..].windows(key.len()).position(|window| window == key).expect("the key") + key.len();
        (json, anchor, at)
    };
    let (_, _, at) = digit(&spec);
    spec.contracts[0].contract.push_str(&"x".repeat(FIRST_COPY - 1 - at));
    let (json, anchor, at) = digit(&spec);
    assert_eq!((at, &json[anchor + at..anchor + at + 5]), (FIRST_COPY - 1, &b"12345"[..]));
    let (read, copied) = copying::<i64>(&json, anchor, "weekend_margin_bps");
    assert_eq!(read, Read::Found(12_345));
    assert!(copied > FIRST_COPY, "the read copies again");
}

#[test]
fn json_short_of_the_spec_s_end_gives_the_members_it_holds_whole_or_none() {
    for spec in specs() {
        let json = serde_json::to_vec(&spec).expect("a spec encodes");
        let key = br#""schedule":"#;
        let at = json.windows(key.len()).position(|window| window == key).expect("a schedule") + key.len();
        let schedule_ends = at + serde_json::to_vec(&spec.schedule).expect("encodes").len();
        for cut in (1..json.len()).step_by(7).chain([schedule_ends - 1, schedule_ends]) {
            let schedule: Option<crate::session::Schedule> = first(&json[..cut], "schedule");
            assert_eq!(schedule.is_some(), cut >= schedule_ends, "{} cut at {cut}", spec.symbol);
            assert!(schedule.is_none_or(|read| read == spec.schedule), "{} cut at {cut}", spec.symbol);
        }
    }
}

#[test]
fn json_that_is_no_spec_s_reads_no_member() {
    for json in [&b""[..], b"[]", b"{}", br#"{"schedule":1}"#] {
        let text = String::from_utf8_lossy(json);
        assert_eq!(first::<crate::session::Schedule>(json, "schedule"), None, "{text}");
        assert_eq!(super::anchor(json), None, "{text}: it holds no anchor");
    }
}

// ── Helpers ──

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
    specs
}

/// Returns BTC with every member of its spec written, including sources, which a binary's spec never lists.
fn every_member() -> MarketSpec {
    let h = Harness::new();
    let btc = (*h.engine.markets[&BTC].spec).clone();
    MarketSpec {
        id: 903,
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

/// Returns what `last` gives for the member `name` when `spec` does not write it. `last` stops at the next member in
/// `LAST` that the spec writes, or at the spec's end.
fn absent<T>(spec: &MarketSpec, name: &str) -> Read<T> {
    let written = [
        ("knock_out", spec.knock_out.is_some()),
        ("option", spec.option.is_some()),
        ("binary", spec.binary.is_some()),
        ("sources", !spec.sources.is_empty()),
    ];
    let rank = |member: &str| LAST.iter().position(|last| *last == member).expect("a last member");
    let next = written.into_iter().find(|(member, written)| *written && rank(member) > rank(name));
    Read::Absent(next.map(|(member, _)| member))
}
