//! A binary expiry's settlement with every account of a book holding a strike of it: the command at the expiry pays
//! each holder, logs one `binary_settled` a strike with the root over its holders' payouts, and derives a row a holder.
//! The book is the binaries tests' (`V107`, BTC-USD priced and its daily and weekly ladders listed) with `accounts()`
//! accounts written into its encoding around one that bought contracts, each holding contracts of one of the daily's
//! strikes, yes or no, as that account holds them.

use std::collections::BTreeMap;

use engine_core::binary::{ExpiryKind, VolChange};
use engine_core::command::AdminCommand;
use engine_core::event::Event;
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, MarketId, Side};
use engine_core::{Engine, Fixed};
use serde_json::{Value, json};

use crate::common::binaries::params;
use crate::common::close_spread::trade;
use crate::common::session_keys::funded_at;
use crate::common::{BTC, Client, Harness};
use crate::report::timed;
use crate::support::{accounts, count, finish, held, report};

const INDEX: &str = "100000";
const MINUTE_MS: i64 = 60_000;
/// A quote prices for a second in the harness's markets, so the window is priced a second at a time.
const SECOND_MS: i64 = 1_000;

/// The command at a daily expiry, every account holding contracts of one of its strikes.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_binary_settlement() {
    held("mass_binary_settlement", mass_binary_settlement_measured);
}

fn mass_binary_settlement_measured() {
    let holders = accounts();
    let (mut h, expiry, strikes) = book(holders);
    h.advance_to(expiry - 31 * MINUTE_MS);
    h.price(BTC, INDEX);
    while h.ts < expiry - 2 * SECOND_MS {
        h.advance_to(h.ts + SECOND_MS);
        h.price(BTC, INDEX);
    }
    // A price a second before the expiry, which settles nothing: what the settling price costs beside the settlement.
    h.advance_to(expiry - SECOND_MS);
    let (_, price_us) = timed(|| h.price(BTC, INDEX));
    // The tree as of the second before, so the root after the settlement times only what it changed.
    h.engine.state_root();
    h.advance_to(expiry);
    let (events, us) = timed(|| h.price(BTC, INDEX));
    let rows = h.engine.take_derived().binary_payouts;
    let (_, root_us) = timed(|| h.engine.state_root());
    // A Friday's weekly settles with the daily.
    let settled = count(&events, |e| matches!(e, Event::BinarySettled(_)));
    assert!(settled >= strikes, "every strike of the daily settles: {settled} of {strikes}");
    assert_eq!(count(&events, |e| matches!(e, Event::BinarySettled(s) if s.void)), 0, "the window was priced");
    assert_eq!(rows.len(), holders + 2, "each holding is a row, the template's two included");
    // What the command logs, and what a `binary_payout` event a holder would have added to it.
    let logged = serde_json::to_string(&events).expect("events encode").len();
    let per_holder: usize =
        rows.iter().map(|row| serde_json::to_string(&row.event()).expect("an event encodes").len() + 1).sum();
    let extra = format!(
        "holders={} strikes={settled} price_us={price_us} root_us={root_us} events_bytes={logged} \
         per_holder_events_bytes={per_holder}",
        rows.len()
    );
    report("mass_binary_settlement", us, &events, &extra);
    finish();
}

/// The book: the binaries tests' launch, BTC's ladders listed, one account holding yes in a daily strike below the
/// index and no in one above it, and `holders` accounts written in, the `n`th holding the `n`th strike of the daily
/// in turn, as the first holds the yes or the no; the daily's expiry and its strike count.
fn book(holders: usize) -> (Harness, i64, usize) {
    let (mut h, client, _) = funded_at(ProtocolVersion::LATEST);
    let at = h.ts + NOTICE_MS;
    let binaries = params();
    h.operator_admin(AdminCommand::AnnounceParams(ParamsNotice {
        binaries: Some(Box::new(binaries.clone())),
        effective_at: at,
        ..ParamsNotice::default()
    }));
    h.advance_to(at);
    let named = ProtocolParams { binaries: Some(binaries), ..h.engine.params().expect("params").clone() };
    h.operator_admin(AdminCommand::SetParams(named));
    h.price(BTC, INDEX);
    h.operator_admin(AdminCommand::SetBinaryVol(VolChange { underlying: BTC, level_bps: 4_500 }));
    let daily = |engine: &Engine| -> BTreeMap<Fixed, (MarketId, i64)> {
        let first = engine.markets().values().filter_map(|m| m.spec.binary.as_ref()).map(|b| b.expiry_ms).min();
        engine
            .markets()
            .values()
            .filter_map(|m| m.spec.binary.as_ref().map(|b| (m.spec.id, b)))
            .filter(|(_, b)| b.kind == ExpiryKind::Daily && Some(b.expiry_ms) == first)
            .map(|(id, b)| (b.strike, (id, b.expiry_ms)))
            .collect()
    };
    let strikes = daily(&h.engine);
    let spot = Fixed::from_int(100_000);
    let (_, &(below, expiry)) = strikes.range(..spot).next_back().expect("a strike below the index");
    let (_, &(above, _)) = strikes.range(spot..).next().expect("a strike above the index");
    let client = Client { expires_at: h.ts + 3_600_000, ..client };
    for (market, side) in [(below, Side::Buy), (above, Side::Sell)] {
        let quote = h.engine.binary_quote(market).expect("quoted");
        let quoted = match side {
            Side::Buy => quote.ask,
            Side::Sell => quote.bid,
        };
        let events = trade(&mut h, &client, market, side, "10", &quoted.to_string());
        assert!(events.iter().any(|e| matches!(e, Event::BinaryFilled(_))), "{events:?}");
    }

    let mut state = serde_json::to_value(&h.engine).expect("encoding");
    let template = state["accounts"][key(client.account).trim_matches('"')].clone();
    let bought = |market: MarketId| template["binaries"][market.to_string()].clone();
    let (yes, no) = (bought(below), bought(above));
    let ids: Vec<MarketId> = strikes.values().map(|(id, _)| *id).collect();
    let mut text = String::from("{");
    for (address, account) in state["accounts"].as_object().expect("accounts") {
        push(&mut text, &json!(address).to_string(), &account.to_string());
    }
    let before = state["accounts"].as_object().expect("accounts").len();
    // Each strike's holders as its market lists them, while the encoding holds them.
    let mut holding: BTreeMap<MarketId, String> = BTreeMap::new();
    for market in &ids {
        let listed = state["markets"][market.to_string()]["binary_holders"].as_array().cloned().unwrap_or_default();
        holding.insert(*market, listed.iter().map(Value::to_string).collect::<Vec<_>>().join(","));
    }
    for index in 0..holders as u64 {
        let account = AccountId(address(index));
        let market = ids[index as usize % ids.len()];
        let mut entry = template.clone();
        let side = if (index as usize / ids.len()).is_multiple_of(2) { &yes } else { &no };
        entry["binaries"] = json!({ market.to_string(): side });
        entry["balance"] = json!(Fixed::from_int(1_000));
        let key = key(account);
        push(&mut text, &key, &entry.to_string());
        let listed = holding.get_mut(&market).expect("a strike");
        if !listed.is_empty() {
            listed.push(',');
        }
        listed.push_str(&key);
    }
    let mut placeholders = vec![("\"@accounts@\"".to_owned(), text + "}")];
    state["accounts"] = json!("@accounts@");
    for (market, listed) in holding {
        state["markets"][market.to_string()]["binary_holders"] = json!(format!("@holders{market}@"));
        placeholders.push((format!("\"@holders{market}@\""), format!("[{listed}]")));
    }
    let mut text = serde_json::to_string(&state).expect("encoding");
    drop(state);
    for (placeholder, body) in placeholders {
        let at = text.find(&placeholder).expect("a placeholder");
        text.replace_range(at..at + placeholder.len(), &body);
    }
    h.engine = serde_json::from_str::<Engine>(&text).expect("the book decodes");
    drop(text);
    h.engine.restore_indexes();
    assert_eq!(h.engine.accounts().len(), before + holders, "the book's accounts and the holders");
    (h, expiry, ids.len())
}

/// The `index`th holder's address.
fn address(index: u64) -> [u8; 20] {
    let mut bytes = [0xb9; 20];
    bytes[12..].copy_from_slice(&index.to_be_bytes());
    bytes
}

/// An account's key in the encoding's maps.
fn key(account: AccountId) -> String {
    serde_json::to_string(&account).expect("an address encodes")
}

/// Appends `"key":value` to a JSON object under construction.
fn push(out: &mut String, key: &str, value: &str) {
    if out.len() > 1 {
        out.push(',');
    }
    out.push_str(key);
    out.push(':');
    out.push_str(value);
}
