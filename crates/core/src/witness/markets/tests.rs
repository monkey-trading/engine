use super::*;
use crate::common::{DE40, Harness, USDJPY};

#[test]
fn a_decoded_market_hashes_and_encodes_as_the_engines_with_its_spec_encoded_until_read() {
    let h = listed();
    let engine = &h.engine;
    let peaks: BTreeSet<MarketId> = [DE40].into();
    let given = decoded(&encode(engine, &peaks)).expect("an encoded section decodes");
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
    }
    assert!(
        engine.markets.values().any(|market| !market.spec.quote_currency().is_usd()),
        "the section carries a market quoted in another currency"
    );
}

#[test]
fn a_section_that_is_not_one_engines_markets_does_not_decode() {
    let h = listed();
    let section = encode(&h.engine, &BTreeSet::new());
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
    let at = spans[0].1.start;
    let mut absent = section.clone();
    absent[at + 4] = 0;
    assert!(section[at + 4] == 0 || malformed(&absent));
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
        let section = encode(&h.engine, &peaks);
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
    let h = listed();
    let section = encode(&h.engine, &BTreeSet::new());
    for (id, span) in spans(&section).expect("spans") {
        let (head, json) = parts(&section[span]);
        let head = &head[..head.len() - 16];
        let market = &h.engine.markets[&id];
        let spec = serde_json::to_vec(&*market.spec).expect("encodes").len();
        let quotes = serde_json::to_vec(&*market.quotes).expect("encodes").len();
        // Every comma in the JSON, those in a string included, is a place a given length could end the spec or quotes.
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
                    assert_eq!((spec_len, quotes_len), (spec, quotes), "market {id}: only its own lengths split it");
                }
                Err(WitnessError::Malformed(_)) => assert_ne!((spec_len, quotes_len), (spec, quotes), "market {id}"),
                Err(other) => panic!("market {id}: {other}"),
            }
        }
    }
}

#[test]
fn leaving_a_market_out_keeps_the_others_and_names_none_it_does_not_give() {
    let h = listed();
    let section = encode(&h.engine, &BTreeSet::new());
    let left = without(&section, USDJPY).expect("the section gives USD-JPY");
    let given = decoded(&left).expect("the rest decodes");
    assert!(!given.markets.contains_key(&USDJPY));
    assert_eq!(given.markets.len() + 1, h.engine.markets.len());
    assert_eq!(ids(&left).len(), given.markets.len());
    assert_eq!(without(&left, USDJPY), None);
}

// ── Helpers ──

/// The markets `bytes` give.
fn decoded(bytes: &[u8]) -> Result<Given, WitnessError> {
    decode(&Arc::from(bytes))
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
