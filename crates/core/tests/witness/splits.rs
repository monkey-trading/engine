//! Tests witnesses that split a market's JSON at a `,"quotes":` inside its quotes. The spec's JSON then runs on into
//! the quotes. The leaf's hash binds the market's bytes, and the witness chooses only where the spec ends. A member
//! read forward from the spec stops before the quotes. A unit that reads only such members therefore gives the honest
//! claim, byte for byte. A unit that decodes the whole spec or reads its binary ends the step, or is rejected. Such a
//! split also leaves the quotes as JSON that does not decode, so a unit that reads the quotes ends the step too. Such a
//! witness gives the honest claim or no claim, and never any other claim.

use super::forged::{joined, sections, split_at_inner_quotes};
use super::*;

/// BTC is quoted by sources named `alpha` and `quotes`, so its quotes contain a second `,"quotes":`. A stress floor on
/// every market then restresses each one in the unit that dispatches it, which reads each spec's knock-out link alone.
/// The stress refresh that follows reads each market's quotes, one market a unit. The dispatch of an order at BTC reads
/// BTC's binary. On a witness split inside BTC's quotes, the JSON given as BTC's spec runs on into the quotes. The
/// binary is read only from a spec's JSON that contains no `,"quotes":`, so that read decodes BTC's whole spec instead.
#[test]
fn a_witness_split_inside_a_market_s_quotes_gives_the_honest_claim_or_none() {
    let (mut h, owner) = family_session(ProtocolVersion::LATEST);
    let quotes = ["alpha", "quotes"].map(|source| common::quote(source, "99500", h.ts)).to_vec();
    h.cmd(Command::Prices { market: BTC, quotes });
    let quoted = h.log.last().expect("the price is logged").seq;
    h.operator_admin(AdminCommand::SetStressFloor { market: None, level: 1 });
    let floor = h.log.last().expect("the floor is logged").seq;
    // `family_session`'s owner is the first client.
    let client = Client::new(1);
    assert_eq!(client.account, owner);
    trade(&mut h, &client, owner, Side::Sell, "0.01", "99000");
    let order = h.log.last().expect("the order is logged").seq;
    // `units` records each unit's seq and phase, and whether it gave the honest claim, in the order the units run.
    let mut units: Vec<(u64, Phase, bool)> = Vec::new();
    prove_log(&h.log, |unit| {
        let seq = unit.input.sequenced().seq;
        if seq <= quoted {
            return;
        }
        let (header, engine, markets, part) = sections(unit.witness);
        // A witness that leaves BTC out has no BTC to split.
        let Some(split) = split_at_inner_quotes(&markets, BTC) else { return };
        let witness = joined(&header, &engine, &split, &part);
        // A step ends at a read that the witness does not decide, which the guest cannot prove.
        let reached = match catch_unwind(AssertUnwindSafe(|| witness.step(unit.input))) {
            Ok(Ok(outcome)) => {
                let claim = serde_json::to_vec(&outcome.claim).expect("a claim encodes");
                let honest = serde_json::to_vec(&unit.outcome.claim).expect("a claim encodes");
                assert_eq!(claim, honest, "seq {seq}: a split witness gives the honest claim");
                true
            }
            // A rejection gives no claim either.
            Ok(Err(_)) => false,
            Err(payload) => {
                let missing = payload.downcast_ref::<engine_core::witness::Missing>();
                assert!(missing.is_some(), "seq {seq}: the step ends at a read the witness does not decide");
                false
            }
        };
        units.push((seq, unit.outcome.report.phase, reached));
    });
    let of = |seq: u64, phase: Phase| -> Vec<bool> {
        units.iter().filter(|unit| (unit.0, unit.1) == (seq, phase)).map(|unit| unit.2).collect()
    };
    let restress = of(floor, Phase::Dispatch);
    assert_eq!(restress.first(), Some(&true), "the floor's dispatch reads each knock-out link from the split witness");
    let refresh = of(floor, Phase::StressMarkets);
    assert!(refresh.len() > 1, "the floor refreshes every market's stress");
    assert_eq!(refresh.iter().filter(|reached| !**reached).count(), 1, "only BTC's refresh reads BTC's quotes");
    let placed = of(order, Phase::Dispatch);
    assert_eq!(placed.first(), Some(&false), "the order's dispatch decodes BTC's whole spec, which ends its step");
}
