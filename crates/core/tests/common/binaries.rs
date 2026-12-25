//! Binary options' launch parameters for the tests and the reference log: the calibration study's proposal for BTC-USD
//! and ETH-USD at the harness's market ids. And a book of holders written into an engine's encoding, for the cases that
//! need more holders than signed trades could make.

use std::collections::BTreeMap;

use engine_core::account::Position;
use engine_core::binary::BinaryParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, MarketId};
use engine_core::{Engine, Fixed};
use serde_json::{Value, json};

use crate::common::Harness;

/// The proposal's parameters (`research/options-calibration/results/binary_proposal.toml`).
pub fn params() -> BinaryParams {
    serde_json::from_str(include_str!("../fixtures/binary_params.json")).expect("the fixture is the proposal's")
}

/// Writes `count` accounts into `h`'s engine through its encoding, the `n`th at `holder(n)`: each a copy of `template`,
/// an account with no CFD position or resting order, with a balance of 1,000 and the holdings `holdings(n)` names in
/// place of the template's. Each market's book counts them, and from `V116` its holders, and the holder and order
/// indexes are rebuilt from the accounts. Their cash comes from nowhere and no command of `h`'s log credits them, so
/// a replay does not hold them.
pub fn write_holders(
    h: &mut Harness,
    template: AccountId,
    count: u64,
    holdings: impl Fn(u64) -> Vec<(MarketId, Position)>,
) {
    write_holders_with(h, template, count, holdings, |_| Fixed::from_int(1_000));
}

/// `write_holders` with the `n`th account's balance `balance(n)`.
pub fn write_holders_with(
    h: &mut Harness,
    template: AccountId,
    count: u64,
    holdings: impl Fn(u64) -> Vec<(MarketId, Position)>,
    balance: impl Fn(u64) -> Fixed,
) {
    let mut state = serde_json::to_value(&h.engine).expect("encoding");
    let copied = state["accounts"][key(template).trim_matches('"')].clone();
    let mut text = String::from("{");
    for (address, account) in state["accounts"].as_object().expect("accounts") {
        push(&mut text, &json!(address).to_string(), &account.to_string());
    }
    // Each market's added yes and no contracts and the premiums behind them, and its added holders.
    let mut added: BTreeMap<MarketId, [Fixed; 4]> = BTreeMap::new();
    let mut holders: BTreeMap<MarketId, u32> = BTreeMap::new();
    let one = Fixed::from_int(1);
    for n in 0..count {
        let mut entry = copied.clone();
        let mut binaries = serde_json::Map::new();
        for (market, holding) in holdings(n) {
            binaries.insert(market.to_string(), json!(holding));
            *holders.entry(market).or_default() += 1;
            let [yes, no, yes_paid, no_paid] = added.entry(market).or_insert([Fixed::ZERO; 4]);
            if holding.qty.is_positive() {
                *yes += holding.qty;
                *yes_paid += holding.qty.mul(holding.entry);
            } else {
                *no -= holding.qty;
                *no_paid += (-holding.qty).mul(one - holding.entry);
            }
        }
        entry["binaries"] = Value::Object(binaries);
        entry["balance"] = json!(balance(n));
        push(&mut text, &key(AccountId(holder(n))), &entry.to_string());
    }
    text.push('}');
    // The exit's convention: the clients' quantity is yes less no, their cost the no contracts negated.
    for (market, [yes, no, yes_paid, no_paid]) in added {
        let held = &h.engine.markets()[&market];
        let (yes, no) = (held.client_qty - held.client_cost + yes, -held.client_cost + no);
        let listed = &mut state["markets"][market.to_string()];
        listed["client_qty"] = json!(yes - no);
        listed["client_cost"] = json!(-no);
        listed["binary_yes_paid"] = json!(held.binary_yes_paid + yes_paid);
        listed["binary_no_paid"] = json!(held.binary_no_paid + no_paid);
        if h.engine.protocol_version() >= ProtocolVersion::V116 {
            listed["holders"] = json!(held.holders + holders[&market]);
        }
    }
    let placeholder = "\"@accounts@\"";
    state["accounts"] = json!("@accounts@");
    let mut encoded = serde_json::to_string(&state).expect("encoding");
    drop(state);
    let at = encoded.find(placeholder).expect("the placeholder");
    encoded.replace_range(at..at + placeholder.len(), &text);
    drop(text);
    h.engine = serde_json::from_str::<Engine>(&encoded).expect("the book decodes");
    h.engine.rebuild_resting();
    h.engine.restore_indexes();
}

/// The `n`th written holder's address.
pub fn holder(n: u64) -> [u8; 20] {
    let mut bytes = [0xb9; 20];
    bytes[12..].copy_from_slice(&n.to_be_bytes());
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
