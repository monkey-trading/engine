//! Markets' bounds a witness leaves out (`engine_core::witness`): a unit that reads no market's bounds gets none, each
//! named and proven held, each forgery of what the witness says it left out is refused, and a unit that reads bounds
//! left out ends the step.

use engine_core::merkle::{Relaid, globals_key};
use engine_core::witness::{Missing, WitnessError};
use serde_json::json;

use super::accounts::tick;
use super::forged::{joined, sections};
use super::*;

#[test]
fn bounds_a_unit_does_not_read_are_left_out_proven_held_and_forging_them_is_refused() {
    let (mut h, _) = family_session(ProtocolVersion::LATEST);
    // The part reaches the leaf a market with no bounds would hold, so a witness naming it meets its own refusal.
    let keys = [Relaid::MarketBounds(u32::MAX).key()].into_iter().collect();
    let (honest, outcome, input) = tick(&mut h, [Vec::new(), Vec::new()], &keys);
    let (header, engine, markets, part) = sections(&honest);
    let step = |header: &serde_json::Value| joined(header, &engine, &markets, &part).step(&input);
    assert_eq!(step(&header).unwrap().claim, outcome.claim, "an honest round trip");
    let left: Vec<u64> =
        header["given"]["bounds_left"].as_array().unwrap().iter().filter_map(|id| id.as_u64()).collect();
    assert!(left.contains(&u64::from(BTC)) && left.contains(&u64::from(ETH)), "{left:?}");
    assert!(engine["operator_bounds"].get("launch_bands").is_none(), "no market's bounds are given");

    // A market's bounds neither given nor left out leave the records the remaining state counts one short.
    let mut forged = header.clone();
    forged["given"]["bounds_left"] = json!(left[1..].to_vec());
    assert_eq!(step(&forged).err(), Some(WitnessError::LeafMismatch(globals_key())), "a market's bounds omitted");
    // A market with no bounds, left out in place of one with them, is no leaf the part shows held.
    let mut forged = header.clone();
    let mut swapped = left[1..].to_vec();
    swapped.push(u64::from(u32::MAX));
    forged["given"]["bounds_left"] = json!(swapped);
    let unheld = format!("bounds of market {} the root does not hold", u32::MAX);
    assert_eq!(step(&forged).err(), Some(WitnessError::Malformed(unheld)), "bounds the root does not hold, left out");
}

/// A listing of ETH reads its bounds, which its witness gives: left out, the step ends, and given and left out at once,
/// the witness is refused.
#[test]
fn a_unit_that_reads_a_markets_bounds_left_out_ends_the_step() {
    quiet_missing();
    let mut h = Harness::emitting_at(ProtocolVersion::LATEST, 1_000_000);
    let fresh = AdminCommand::SetBenchmarkRate { benchmark: "FRESH".into(), annual_bps: 10_000 };
    assert_eq!(h.operate(fresh).last(), Some(&Event::AdminApplied));
    let mut spec = h.engine.markets()[&ETH].spec.clone();
    spec.financing.benchmark = "FRESH".into();
    assert_eq!(h.operate(AdminCommand::UpsertMarket(spec)).last(), Some(&Event::AdminApplied));
    let (mut ended, mut both) = (0, 0);
    prove_log(&h.log, |unit| {
        let (header, engine, markets, part) = sections(unit.witness);
        if engine["operator_bounds"]["launch_bands"].get(ETH.to_string()).is_none() {
            return;
        }
        let left_out = unit.witness.without(&["bounds", &ETH.to_string()]).expect("the witness gives ETH's bounds");
        let payload = catch_unwind(AssertUnwindSafe(|| left_out.step(unit.input))).expect_err("the step ends");
        assert_eq!(payload.downcast_ref::<Missing>(), Some(&Missing::Entries), "the panic's payload");
        ended += 1;
        let mut forged = header.clone();
        let mut left = forged["given"]["bounds_left"].as_array().cloned().unwrap_or_default();
        left.push(json!(ETH));
        forged["given"]["bounds_left"] = json!(left);
        let refused = joined(&forged, &engine, &markets, &part).step(unit.input).err();
        let both_ways = WitnessError::Malformed("a market's bounds both given and left out".into());
        assert_eq!(refused, Some(both_ways), "bounds given and left out");
        both += 1;
    });
    assert!(ended > 0 && both == ended, "{ended} units read ETH's bounds");
}
