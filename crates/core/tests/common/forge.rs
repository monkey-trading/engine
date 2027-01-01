//! This module builds forged witnesses for the tests of what a step rejects.
//!
//! This module splits a witness into its sections as `Witness::encode` lays them out, and joins them back. It also
//! runs the forgeries that leave one entry of an account given in part undecided.

use std::panic::{AssertUnwindSafe, catch_unwind};

use engine_core::types::MarketId;
use engine_core::witness::{Missing, Witness};
use serde_json::{Value, json};

use super::witness::Unit;

/// A witness's sections as `Witness::encode` lays them out: its header's JSON, the engine's JSON, its markets' bytes
/// and the part's bytes.
pub type Sections = (Value, Value, Vec<u8>, Vec<u8>);

/// Returns a witness's sections (`Sections`).
pub fn sections(witness: &Witness) -> Sections {
    let bytes = witness.encode();
    let len = |at: usize| usize::try_from(u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())).unwrap();
    let header_end = 8 + len(0);
    let engine_end = header_end + 8 + len(header_end);
    let markets_end = engine_end + 8 + len(engine_end);
    let header = serde_json::from_slice(&bytes[8..header_end]).unwrap();
    let engine = serde_json::from_slice(&bytes[header_end + 8..engine_end]).unwrap();
    (header, engine, bytes[engine_end + 8..markets_end].to_vec(), bytes[markets_end..].to_vec())
}

/// Returns the witness whose sections are `header`, `engine`, `markets` and `part`.
pub fn joined(header: &Value, engine: &Value, markets: &[u8], part: &[u8]) -> Witness {
    let mut bytes = Vec::new();
    for json in [header, engine] {
        let text = serde_json::to_vec(json).unwrap();
        bytes.extend(u64::try_from(text.len()).unwrap().to_le_bytes());
        bytes.extend(text);
    }
    bytes.extend(u64::try_from(markets.len()).unwrap().to_le_bytes());
    bytes.extend(markets);
    bytes.extend(part);
    Witness::decode(&bytes).expect("a forged witness still decodes")
}

/// Runs every forgery of `unit`'s witness that leaves one entry of an account given in part undecided at a market.
/// Returns each market where such a forgery ended the step with `Missing::IndexUndecided`.
///
/// Each forgery takes one position, with its open time and levels, or one bet, out of the engine's encoding. It then
/// raises the count of entries the witness says it left out. A forged witness must end the step, be rejected, or
/// reach the honest claim. This function panics if one reaches another claim, since the step would then have read an
/// incomplete index without knowing.
pub fn undecided_forgeries(unit: &Unit<'_>) -> Vec<MarketId> {
    let (header, engine, markets, part) = sections(unit.witness);
    let Some(entries) = header["given"]["entries"].as_object() else { return Vec::new() };
    let mut ended = Vec::new();
    for key in entries.keys() {
        for (maps, count) in [(&["positions", "opened_at", "levels"][..], "positions"), (&["binaries"][..], "bets")] {
            let held: Vec<String> =
                engine["accounts"][key][maps[0]].as_object().into_iter().flatten().map(|(m, _)| m.clone()).collect();
            for market in held {
                let mut forged_engine = engine.clone();
                for map in maps {
                    if let Some(entries) = forged_engine["accounts"][key].get_mut(*map).and_then(Value::as_object_mut) {
                        entries.remove(&market);
                    }
                }
                let mut forged_header = header.clone();
                let left = forged_header["given"]["entries"][key][count].as_u64().unwrap_or(0);
                forged_header["given"]["entries"][key][count] = json!(left + 1);
                let forged = joined(&forged_header, &forged_engine, &markets, &part);
                let step = catch_unwind(AssertUnwindSafe(|| forged.step(unit.input)));
                match step {
                    Err(payload) => {
                        if let Some(Missing::IndexUndecided(at)) = payload.downcast_ref::<Missing>() {
                            assert_eq!(at.to_string(), market, "the step ends at the market whose entry is undecided");
                            ended.push(*at);
                        }
                    }
                    Ok(Ok(outcome)) => {
                        assert_eq!(outcome.claim, unit.outcome.claim, "{key}'s entry at {market} left out")
                    }
                    Ok(Err(_)) => {}
                }
            }
        }
    }
    ended
}
