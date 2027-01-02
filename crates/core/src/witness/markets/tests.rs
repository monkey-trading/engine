use super::*;
use crate::common::{BTC, DE40, Harness, USDJPY};
use crate::protocol::ProtocolVersion;

#[test]
fn a_decoded_market_hashes_and_encodes_as_the_engines_with_its_spec_encoded_until_read() {
    for (h, given_peaks) in [(listed(), DE40), (trading(), BTC)] {
        round_trip(&h.engine, &[given_peaks].into());
    }
    assert!(
        listed().engine.markets.values().any(|market| !market.spec.quote_currency().is_usd()),
        "the section carries a market quoted in another currency"
    );
    let trading = trading();
    let btc = &trading.engine.markets[&BTC];
    assert!(btc.mark.is_some() && !btc.quotes.is_empty() && btc.holders > 0 && btc.trail_peaks.held() > 0, "{btc:?}");
}

/// Encodes `engine`'s markets with the peaks of `peaks` given, and checks each decodes as the engine holds it.
fn round_trip(engine: &crate::engine::Engine, peaks: &BTreeSet<MarketId>) {
    let given = decoded(&encode(engine, &every(engine), peaks)).expect("an encoded section decodes");
    assert_eq!(given.markets.len(), engine.markets.len());
    let version = engine.protocol_version;
    for (id, market) in &*engine.markets {
        let decoded = &given.markets[id];
        assert!(!decoded.spec.is_decoded(), "market {id}'s spec is read only when a unit reads it");
        assert_eq!(given.leaves[&market_key(*id)], MarketLeaf::of(market, version).value_hash(), "market {id}");
        assert_eq!(MarketLeaf::rest_json(decoded, version), MarketLeaf::rest_json(market, version), "market {id}");
        assert!(!decoded.spec.is_decoded(), "encoding market {id} reads its spec's JSON as given");
        assert_eq!(decoded.spec.quote_currency(), market.spec.quote_currency(), "market {id}");
        assert_eq!(*decoded.spec, *market.spec, "market {id}");
        // Peaks given by their count alone hold no record price; the step leaves out those its header does not name.
        assert!(!decoded.trail_peaks.is_elided(), "market {id}");
        assert!(peaks.contains(id) || decoded.trail_peaks.is_empty_of_prices(), "market {id}");
        assert_eq!(decoded.trail_peaks.held(), market.trail_peaks.held(), "market {id}");
        assert_eq!(*decoded.quotes, *market.quotes, "market {id}");
        assert_eq!((decoded.mark, decoded.fx_mark, decoded.holders), (market.mark, market.fx_mark, market.holders));
    }
}

#[test]
fn a_section_that_is_not_one_engines_markets_does_not_decode() {
    let h = trading();
    let section = encode(&h.engine, &every(&h.engine), &BTreeSet::new());
    let spans = spans(&section).expect("an encoded section has spans");
    let malformed = |bytes: &[u8]| matches!(decoded(bytes), Err(WitnessError::Malformed(_)));
    // Cut short, or with a byte past its end.
    assert!(malformed(&section[..section.len() - 1]));
    assert!(malformed(&[section.as_slice(), &[0]].concat()));
    // Two markets in decreasing order, and one given twice.
    let (first, second) = (&section[spans[0].1.clone()], &section[spans[1].1.clone()]);
    let pair = |a: &[u8], b: &[u8]| [&2u64.to_le_bytes()[..], a, b].concat();
    assert!(malformed(&pair(second, first)));
    assert!(malformed(&pair(first, first)));
    assert!(decoded(&pair(first, second)).is_ok());
    // A mark flagged absent that holds an amount, a quote currency no tag names, and USD with an FX market.
    let btc = spans.iter().find(|(id, _)| *id == BTC).expect("BTC is listed").1.start;
    assert_eq!(section[btc + 4], 1, "BTC has a mark");
    let mut absent = section.clone();
    absent[btc + 4] = 0;
    assert!(malformed(&absent));
    let at = spans[0].1.start;
    let currency_at = at + 4 + 2 * 17 + 2 * 16;
    let mut tag = section.clone();
    tag[currency_at] = 4;
    assert!(malformed(&tag));
    let usd = spans.iter().find(|(id, _)| h.engine.markets[id].spec.quote_currency().is_usd()).expect("a USD market");
    let mut usd_fx = section.clone();
    usd_fx[usd.1.start + 4 + 2 * 17 + 2 * 16 + 1] = 1;
    assert!(malformed(&usd_fx));
    // A peaks flag other than 0 or 1.
    let mut flag = section.clone();
    flag[currency_at + 5] = 2;
    assert!(malformed(&flag));
}

#[test]
fn peaks_given_or_left_out_cover_the_stops_the_markets_json_counts() {
    let h = listed();
    let id = *h.engine.markets.keys().next().expect("a market");
    for given in [false, true] {
        let peaks: BTreeSet<MarketId> = if given { [id].into() } else { BTreeSet::new() };
        let section = encode(&h.engine, &every(&h.engine), &peaks);
        let span = spans(&section).expect("spans")[0].1.clone();
        let (head, json) = parts(&section[span]);
        // The market's JSON counts a stop its peaks do not hold: the member goes at its end.
        let counted = [&json[..json.len() - 1], br#","trail_stops":1}"#].concat();
        let mut one = 1u64.to_le_bytes().to_vec();
        one.extend_from_slice(head);
        put(&mut one, &counted);
        match decoded(&one) {
            Ok(decoded) if !given => {
                assert_eq!(decoded.markets[&id].trail_peaks.held(), 1, "given by count, they count it")
            }
            Err(WitnessError::Malformed(reason)) if given => assert!(reason.contains("peaks"), "{reason}"),
            other => panic!("peaks given: {given}: {}", other.is_ok()),
        }
    }
}

#[test]
fn a_market_splits_only_where_its_spec_and_quotes_end() {
    for h in [listed(), trading()] {
        splits_only_at_its_own_lengths(&h);
    }
}

/// Every split of each of `h`'s markets but its own is refused.
fn splits_only_at_its_own_lengths(h: &Harness) {
    let section = encode(&h.engine, &every(&h.engine), &BTreeSet::new());
    for (id, span) in spans(&section).expect("spans") {
        let (head, json) = parts(&section[span]);
        let head = &head[..head.len() - 16];
        let market = &h.engine.markets[&id];
        let spec = serde_json::to_vec(&*market.spec).expect("encodes").len();
        let quotes = serde_json::to_vec(&*market.quotes).expect("encodes").len();
        // Every comma in the JSON, those in a string included, is a place a given length could end the spec or quotes.
        // Each length moved alone moves where the quotes end, which the members after them refuse; both moved to keep
        // that end is `a_split_at_a_quotes_source_named_quotes_leaves_a_spec_and_quotes_that_decode_as_nothing`.
        let commas: Vec<usize> = json.iter().enumerate().filter(|(_, byte)| **byte == b',').map(|(at, _)| at).collect();
        let quotes_at = REST_OPENING.len() + spec + REST_QUOTES.len();
        let specs = commas.iter().filter_map(|at| at.checked_sub(REST_OPENING.len())).map(|len| (len, quotes));
        let quoted = commas.iter().filter_map(|at| at.checked_sub(quotes_at)).map(|len| (spec, len));
        let near = [(0, quotes), (spec - 1, quotes), (spec + 1, quotes), (spec, quotes + 1), (spec, json.len())];
        for (spec_len, quotes_len) in specs.chain(quoted).chain(near) {
            let mut one = 1u64.to_le_bytes().to_vec();
            one.extend_from_slice(head);
            one.extend_from_slice(&(spec_len as u64).to_le_bytes());
            one.extend_from_slice(&(quotes_len as u64).to_le_bytes());
            put(&mut one, json);
            match decoded(&one) {
                Ok(given) => {
                    let given = &given.markets[&id];
                    // A split the tail allows leaves each part decoding only as what the leaf commits, or not at all.
                    let decodes = |json: Option<&[u8]>, expected: Vec<u8>| {
                        json.is_some_and(|json| json == expected.as_slice())
                            || serde_json::from_slice::<serde_json::Value>(json.unwrap_or_default()).is_err()
                    };
                    assert!(decodes(given.spec.json(), serde_json::to_vec(&*market.spec).unwrap()), "{id}: {spec_len}");
                    assert!(decodes(given.quotes.json(), serde_json::to_vec(&*market.quotes).unwrap()), "{id}");
                    assert_eq!(
                        (spec_len, quotes_len),
                        (spec, quotes),
                        "market {id}: only its quotes' own end splits it"
                    );
                }
                Err(WitnessError::Malformed(_)) => assert_ne!((spec_len, quotes_len), (spec, quotes), "market {id}"),
                Err(other) => panic!("market {id}: {other}"),
            }
        }
    }
}

#[test]
fn a_split_at_a_quotes_source_named_quotes_leaves_a_spec_and_quotes_that_decode_as_nothing() {
    // A source named `quotes` puts `,"quotes":` inside the quotes too: a spec length ending there and a quotes length
    // ending where the true quotes do keep what follows them, so the section decodes, but neither part is a value.
    let mut h = trading();
    for source in ["a", "quotes"] {
        let mid = crate::Fixed::from_int(1);
        let quote = crate::price::SourceQuote { source: source.into(), mid, ts: 0, contract: None };
        h.engine.markets.get_mut(&BTC).expect("BTC").quotes.insert(source.into(), quote);
    }
    let section = encode(&h.engine, &every(&h.engine), &BTreeSet::new());
    let span = spans(&section).expect("spans").into_iter().find(|(id, _)| *id == BTC).expect("BTC").1;
    let (head, json) = parts(&section[span]);
    let head = &head[..head.len() - 16];
    let market = &h.engine.markets[&BTC];
    let spec = serde_json::to_vec(&*market.spec).expect("encodes").len();
    let quotes = serde_json::to_vec(&*market.quotes).expect("encodes").len();
    let quotes_at = REST_OPENING.len() + spec + REST_QUOTES.len();
    let inner =
        json[quotes_at..].windows(REST_QUOTES.len()).position(|w| w == REST_QUOTES).expect("the source") + quotes_at;
    let (spec_len, quotes_len) = (inner - REST_OPENING.len(), quotes_at + quotes - inner - REST_QUOTES.len());
    let mut one = 1u64.to_le_bytes().to_vec();
    one.extend_from_slice(head);
    one.extend_from_slice(&(spec_len as u64).to_le_bytes());
    one.extend_from_slice(&(quotes_len as u64).to_le_bytes());
    put(&mut one, json);
    let given = decoded(&one).expect("what follows the quotes is the market's own");
    let forged = &given.markets[&BTC];
    let value = |json: Option<&[u8]>| serde_json::from_slice::<serde_json::Value>(json.expect("encoded")).is_ok();
    assert!(!value(forged.spec.json()) && !value(forged.quotes.json()), "neither part is a JSON value");
    assert_eq!(forged.spec.is_binary(), Some(false), "BTC's spec, which the JSON opens with, holds no binary");
    let version = h.engine.protocol_version;
    assert_eq!(MarketLeaf::rest_json(forged, version).0, json, "the parts spliced back are the market's JSON");
    let read = |read: &dyn Fn()| std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).err();
    for ended in [read(&|| _ = forged.spec.symbol.len()), read(&|| _ = forged.quotes.len())] {
        let payload = ended.expect("a unit reading either part ends the step");
        assert_eq!(payload.downcast_ref::<crate::tracked::Missing>(), Some(&crate::tracked::Missing::Value));
    }
}

#[test]
fn a_witness_that_ends_a_spec_inside_its_sources_is_refused() {
    // BTC's one source maps a contract coded `quotes` after another, which puts a `,"quotes":` inside BTC's sources.
    // The witness ends BTC's spec there, and ends BTC's quotes where an honest witness ends them. The spec's JSON then
    // ends inside the sources.
    // The pass over its members cannot walk that JSON, and the JSON does not decode as a spec. The step must reject the
    // witness, since it cannot tell whether the holder's position in BTC is a bet.
    use crate::command::{Command, Sequenced};
    use crate::machine::{CommandInput, Continuation};
    use crate::witness::{Builder, Keep, Listed, WitnessError};
    let mut h = trading();
    let holder = crate::common::Client::new(1).account;
    let contracts = [("A1", "XA1"), ("quotes", "XQ")].map(|(code, symbol)| (code.to_owned(), symbol.to_owned()));
    let source =
        crate::market::ListedSource { name: "venue".into(), product: "BTC".into(), contracts: contracts.into() };
    h.engine.markets.get_mut(&BTC).expect("BTC").spec.sources = vec![source];
    h.engine.state_root();
    let seq = h.engine.last_seq().map_or(0, |seq| seq + 1);
    let input = CommandInput::new(Sequenced { seq, ts: h.ts + 1_000, cmd: Command::Tick }, None);
    let continuation = Continuation::init(seq, h.ts + 1_000, input.commitment(), false);
    let keep = Keep { whole_accounts: [holder].into(), ..Keep::default() };
    let lists = [vec![Listed::Account(holder)], Vec::new()];
    let (honest, outcome) = Builder::new(&h.engine).prove(&continuation, &input, lists, keep).expect("a witness");
    assert_eq!(honest.clone().step(&input).expect("the honest witness steps").claim, outcome.claim);
    let mut forged = honest.clone();
    forged.markets = Shared::from(ended_in_sources(&honest.markets, BTC));
    let refused = forged.step(&input).expect_err("the step refuses the witness");
    assert!(matches!(&refused, WitnessError::Malformed(reason) if reason.contains("no spec")), "{refused:?}");
}

#[test]
fn a_futures_state_reads_from_the_tail_as_it_decodes() {
    // The tail keeps the next contract's quotes as their JSON and reads them after. It takes exactly the futures states
    // that decoding takes, each with the same value.
    let quote = |source: &str, contract: &str| {
        format!(r#"{{"source":"{source}","mid":"6040.25","ts":1700000000000,"contract":"{contract}"}}"#)
    };
    let quotes = format!(r#"{{"alpha":{},"beta":{}}}"#, quote("alpha", "ESH7"), quote("beta", "ESH7"));
    let states = [
        format!(r#"{{"contract":"ESZ6","adjustment":"0","next_quotes":{quotes}}}"#),
        r#"{"contract":"ESZ6","adjustment":"-1.5","next_quotes":{},"gap":"2","front_unpriced_since":5}"#.to_owned(),
        format!(r#"{{"contract":"ESZ6","adjustment":"0","next_quotes":{quotes},"other":1}}"#),
        format!(r#"{{"contract":"ESZ6","adjustment":"0","next_quotes": {{ "alpha" : {} }} }}"#, quote("alpha", "X")),
        r#"{"contract":"ESZ6","adjustment":"0","next_quotes":5}"#.to_owned(),
        r#"{"contract":"ESZ6","adjustment":"0","next_quotes":{"alpha":{"mid":"1"}}}"#.to_owned(),
        r#"{"contract":"ESZ6","adjustment":"0"}"#.to_owned(),
        format!(r#"{{"contract":"ESZ6","adjustment":"0","next_quotes":{quotes},"next_quotes":{quotes}}}"#),
    ];
    for state in states {
        let decoded = serde_json::from_str::<FuturesState>(&state).ok();
        let read = serde_json::from_str::<Futures<'_>>(&state).ok().and_then(|futures| futures.state().ok());
        assert_eq!(read, decoded, "{state}");
    }
}

#[test]
fn leaving_a_market_out_keeps_the_others_and_names_none_it_does_not_give() {
    let h = listed();
    let section = encode(&h.engine, &every(&h.engine), &BTreeSet::new());
    let left = without(&section, USDJPY).expect("the section gives USD-JPY");
    let given = decoded(&left).expect("the rest decodes");
    assert!(!given.markets.contains_key(&USDJPY));
    assert_eq!(given.markets.len() + 1, h.engine.markets.len());
    assert_eq!(ids(&left).len(), given.markets.len());
    assert_eq!(without(&left, USDJPY), None);
}

// ── Helpers ──

/// Every market `engine` lists.
fn every(engine: &crate::engine::Engine) -> BTreeSet<MarketId> {
    (*engine.markets).keys().copied().collect()
}

/// The markets `bytes` give.
fn decoded(bytes: &[u8]) -> Result<GivenMarkets, WitnessError> {
    decode(&Shared::from(bytes.to_vec()))
}

/// Returns the section `markets` with market `id`'s spec ended at the first `,"quotes":` inside the spec, where the
/// market's quotes still end. Panics when the section gives no market `id` or its spec holds no `,"quotes":`.
fn ended_in_sources(markets: &[u8], id: MarketId) -> Vec<u8> {
    let spans = spans(markets).expect("spans");
    let mut out = (spans.len() as u64).to_le_bytes().to_vec();
    for (held, span) in spans {
        let market = &markets[span];
        if held != id {
            out.extend_from_slice(market);
            continue;
        }
        let (head, json) = parts(market);
        let lengths = head.len() - 16;
        let spec = u64::from_le_bytes(head[lengths..lengths + 8].try_into().expect("eight bytes")) as usize;
        let quotes = u64::from_le_bytes(head[lengths + 8..].try_into().expect("eight bytes")) as usize;
        let quotes_at = REST_OPENING.len() + spec + REST_QUOTES.len();
        let inner = json[REST_OPENING.len()..].windows(REST_QUOTES.len()).position(|w| w == REST_QUOTES);
        let inner = inner.expect("a `,\"quotes\":` inside the spec") + REST_OPENING.len();
        assert!(inner < quotes_at - REST_QUOTES.len(), "the first `,\"quotes\":` is inside the spec");
        out.extend_from_slice(&head[..lengths]);
        out.extend_from_slice(&((inner - REST_OPENING.len()) as u64).to_le_bytes());
        out.extend_from_slice(&((quotes_at + quotes - inner - REST_QUOTES.len()) as u64).to_le_bytes());
        put(&mut out, json);
    }
    out
}

/// A market's bytes as the part before its JSON, its spec's length included, and the JSON.
fn parts(market: &[u8]) -> (&[u8], &[u8]) {
    let mut reader = Reader { bytes: market, at: 4 + 2 * 17 + 2 * 16 + 5 };
    if reader.array::<1>().expect("a peaks flag") == [1] {
        reader.part().expect("peaks");
    }
    reader.u64().expect("the spec's length");
    reader.u64().expect("the quotes' length");
    let head = reader.at;
    (&market[..head], reader.part().expect("the JSON"))
}

/// An engine with crypto, equity and FX markets, one quoted in yen and one in euros.
fn listed() -> Harness {
    Harness::fx()
}

/// An engine at the latest version with BTC priced from two sources and held long with a trailing stop.
fn trading() -> Harness {
    let (mut h, client, _) = crate::common::session_keys::funded_at(ProtocolVersion::LATEST);
    let trail = crate::common::levels::trailing(None, Some(100));
    crate::common::levels::open_with(&mut h, &client, BTC, crate::types::Side::Buy, "0.5", "100000", trail);
    h
}
