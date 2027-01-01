//! Tests of the parts of the remaining state that have leaves of their own in protocol version `V123` and later.
//!
//! The session lists, quotes and trades binary bets, and leaves a parameter notice pending that most units never read.
//! Every unit proves from a witness that gives exactly the parts that the unit reads. A witness that forges a part, or
//! misstates which parts it leaves out, is rejected. A change to any kind of part fails against that part's leaf. The
//! activation of `V123` moves one part a unit, and every unit of the activation proves from its witness.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::trading::buy;
use super::*;
use chrono::{TimeZone, Utc};
use common::spreads::tenths;
use common::witness::{Proved, Unit, copy, prove_command, prove_log, quiet_missing};
use common::{ETH, f, market};
use engine_core::Engine;
use engine_core::benchmark::{BenchmarkBatch, BenchmarkRate};
use engine_core::machine::{CommandInput, Continuation, Horizon};
use engine_core::market::{ListedSource, MarketSpec};
use engine_core::merkle::{Lodging, globals_key};
use engine_core::options::{OptionConfig, OptionKind, OptionSpec, SurfaceChange};
use engine_core::session::Schedule;
use engine_core::types::AssetClass;
use engine_core::witness::{Builder, Keep, Missing, Outcome, Witness, WitnessError};
use serde_json::{Value, json};

/// Lists BTC's ladders at the latest version, leaves a parameter notice pending, buys a bet and prices BTC again.
fn session() -> Harness {
    let (mut h, client) = launched(params());
    let closeout = h.engine.params().expect("parameters").closeout_level_bps;
    let notice =
        ParamsNotice { closeout_level_bps: Some(closeout), effective_at: h.ts + NOTICE_MS, ..Default::default() };
    h.operator_admin(AdminCommand::AnnounceParams(notice));
    set_level(&mut h, LEVEL);
    let strike = ladder(&h, ExpiryKind::Daily)[0];
    buy(&mut h, &client, strike, "10");
    h.price(BTC, "100500");
    h
}

#[test]
fn every_unit_proves_from_a_witness_that_gives_exactly_the_parts_it_reads() {
    quiet_missing();
    let h = session();
    let (mut ended, mut notice_left) = (0, 0);
    let proved = prove_log(&h.log, |unit| {
        let given = given(unit.engine, unit.witness);
        assert!(unit.keep.lodged.is_subset(&given), "the parts the unit read on the whole engine are given");
        if unit.witness.lodged_left().contains(&Lodging::ParamsNotice) {
            notice_left += 1;
        }
        // Each part given is read: a witness that leaves it out ends the step.
        for part in &given {
            let keep =
                Keep { lodged: given.iter().filter(|other| *other != part).cloned().collect(), ..unit.keep.clone() };
            match catch_unwind(AssertUnwindSafe(|| widened(unit, &keep))) {
                Err(payload) => assert_eq!(payload.downcast_ref::<Missing>(), Some(&Missing::Lodged), "{part:?}"),
                Ok(Err(e)) => panic!("without {part:?}, the step rejects the witness with {e} rather than end"),
                Ok(Ok(_)) => panic!("without {part:?}, which the witness gave, the step reaches a claim"),
            }
            ended += 1;
        }
    });
    assert!(proved.sparse > 20, "{proved:?}");
    assert!(notice_left > proved.sparse / 2, "most units leave the pending notice out: {notice_left} of {proved:?}");
    assert!(ended > 10, "{ended} parts given, each ending the step when left out");
}

#[test]
fn a_unit_that_keeps_a_restore_point_is_given_only_the_parts_it_reads() {
    let h = session();
    let (last, before) = h.log.split_last().expect("a command");
    // The guard falls at the first unit, so the price's first unit keeps the engine's state at INIT.
    let horizon = Horizon { units: 17, reserve: 16 };
    let replay = || {
        let mut engine = Engine::new();
        before.iter().for_each(|sequenced| drop(engine.apply(sequenced).expect("in sequence")));
        engine.set_horizon(horizon);
        engine
    };
    let (mut lead, mut whole, mut proved) = (replay(), replay(), Proved::default());
    let mut left = Vec::new();
    prove_command(&mut lead, &mut whole, last, false, &mut proved, &mut |unit| {
        left.push(unit.witness.lodged_left().contains(&Lodging::ParamsNotice));
    });
    assert!(proved.sparse >= 2, "{proved:?}");
    assert!(left.iter().all(|out| *out), "every unit leaves the pending notice out: {left:?}");
}

#[test]
fn a_witness_that_forges_or_misstates_a_part_is_rejected() {
    let h = session();
    let market = BTC.to_string();
    let mut checked = BTreeSet::new();
    prove_log(&h.log, |unit| {
        let (given, left) = (given(unit.engine, unit.witness), unit.witness.lodged_left().clone());
        let with = |part: Lodging| left.iter().cloned().chain([part]).collect::<BTreeSet<_>>();
        let step = |witness: Option<Witness>| witness.expect("the encoding is JSON").step(unit.input);
        let malformed = |result: Result<Outcome, WitnessError>, text: &str| {
            assert!(matches!(&result, Err(WitnessError::Malformed(reason)) if reason.contains(text)), "{result:?}");
        };
        let mismatched = |result: Result<Outcome, WitnessError>, key| {
            assert!(matches!(result, Err(WitnessError::LeafMismatch(at)) if at == key), "{result:?}");
        };
        if unit.engine.pending_ceiling().is_none() && checked.insert("no holder") {
            malformed(step(unit.witness.forged(|_| {}, with(Lodging::CeilingListing))), "no state to hold it");
        }
        if checked.insert("absent key") {
            mismatched(step(unit.witness.forged(|_| {}, with(Lodging::Level(99_999)))), globals_key());
        }
        if given.contains(&Lodging::Windows(BTC)) && checked.insert("given and left out") {
            malformed(step(unit.witness.forged(|_| {}, with(Lodging::Windows(BTC)))), "both given and left out");
            let drop_btc = |engine: &mut serde_json::Value| {
                drop(engine["binaries"]["windows"].as_object_mut().and_then(|windows| windows.remove(&market)));
            };
            let dropped = unit.witness.forged(drop_btc, left.clone());
            mismatched(step(dropped), globals_key());
        }
        if left.contains(&Lodging::Windows(BTC)) && checked.insert("unnamed key") {
            let named: BTreeSet<Lodging> =
                left.iter().filter(|part| **part != Lodging::Windows(BTC)).cloned().collect();
            mismatched(step(unit.witness.forged(|_| {}, named)), globals_key());
        }
        if given.contains(&Lodging::Level(BTC)) && checked.insert("stale level") {
            let stale = |engine: &mut serde_json::Value| {
                let level = &mut engine["binaries"]["levels"][&market]["level_bps"];
                *level = (level.as_i64().expect("a level") + 1).into();
            };
            mismatched(step(unit.witness.forged(stale, left.clone())), Lodging::Level(BTC).key());
        }
        let named = unit.engine.params().is_some_and(|params| params.binaries.is_some());
        if named && given.contains(&Lodging::ParamsBinaries) && checked.insert("binary terms as none") {
            let none =
                |engine: &mut serde_json::Value| drop(engine["params"].as_object_mut().map(|p| p.remove("binaries")));
            mismatched(step(unit.witness.forged(none, left.clone())), Lodging::ParamsBinaries.key());
        }
    });
    let all = ["no holder", "absent key", "given and left out", "unnamed key", "stale level", "binary terms as none"];
    assert_eq!(checked, all.into_iter().collect(), "every forgery was tried");
}

#[test]
fn every_kind_of_part_binds_its_value_to_its_leaf() {
    let (mut h, _) = launched(params());
    with_surfaces(&mut h);
    set_level(&mut h, LEVEL);
    hold_every_part(&mut h);
    h.price(BTC, "100500");
    let last = h.log.last().expect("a command").seq;
    let mut kinds = BTreeSet::new();
    prove_log(&h.log, |unit| {
        if unit.input.sequenced().seq != last || !kinds.is_empty() {
            return;
        }
        // The witness gives every part, and the test then changes each part in turn. The witness gives each listing
        // notice with its market's bounds, because a witness that leaves out a market's bounds leaves out its notice
        // too.
        let every: BTreeSet<Lodging> =
            unit.engine.lodged_now().into_iter().filter(|(_, held)| *held).map(|(part, _)| part).collect();
        let mut keep = Keep { lodged: every.clone(), ..unit.keep.clone() };
        keep.bounds.extend(every.iter().filter_map(|part| match part {
            Lodging::ListingNotice(market) => Some(*market),
            _ => None,
        }));
        let (witness, _) = widened(unit, &keep).expect("a witness that gives every part proves the unit");
        assert!(witness.lodged_left().is_empty(), "the witness gives every part");
        for part in &keep.lodged {
            let result = witness.forged(forgery(part), BTreeSet::new()).expect("the encoding is JSON").step(unit.input);
            assert!(
                matches!(&result, Err(WitnessError::LeafMismatch(at)) if *at == part.key()),
                "{part:?}: {result:?}"
            );
            kinds.insert(format!("{part:?}").split('(').next().expect("a name").to_owned());
        }
    });
    assert_eq!(kinds.len(), 12, "a part of every kind was changed: {kinds:?}");
}

#[test]
fn a_part_left_out_before_it_has_a_leaf_of_its_own_is_rejected() {
    let (mut h, _) = launched_at(ProtocolVersion::V122, params());
    set_level(&mut h, LEVEL);
    let mut tried = 0;
    prove_log(&h.log, |unit| {
        if unit.engine.protocol_version() == ProtocolVersion::V122 && tried == 0 {
            let left = BTreeSet::from([Lodging::ParamsBinaries]);
            let result = unit.witness.forged(|_| {}, left).expect("the encoding is JSON").step(unit.input);
            let reason = "which is not in a leaf of its own";
            assert!(matches!(&result, Err(WitnessError::Malformed(text)) if text.contains(reason)), "{result:?}");
            tried += 1;
        }
    });
    assert_eq!(tried, 1);
}

#[test]
fn v123s_activation_moves_one_part_a_unit_and_each_unit_proves_from_its_witness() {
    let (mut h, _) = launched_at(ProtocolVersion::V122, params());
    with_surfaces(&mut h);
    set_level(&mut h, LEVEL);
    let state = serde_json::to_value(&h.engine).expect("the engine encodes");
    let keyed = |path: &str| state.pointer(path).and_then(|map| map.as_object()).map_or(0, |map| map.len());
    let underlyings = ["/options", "/binaries/windows", "/binaries/levels", "/benchmark_history"].map(keyed);
    assert_eq!(underlyings[0], 2, "BTC's and ETH's option surfaces are held: {underlyings:?}");
    assert!(underlyings[1] > 0 && underlyings[2] > 0, "BTC's windows and level are held: {underlyings:?}");
    // The seven parts the state always holds, and each underlying's and each benchmark's.
    let parts = 7 + underlyings.iter().sum::<usize>();
    let mut engine = copy(&h.engine);
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V123 });
    // The activation unit by unit, each from the encodings of the engine and the continuation the unit before left.
    let activation = h.log.last().expect("the activation is logged").clone();
    let input = CommandInput::new(activation.clone(), None);
    let mut continuation = Continuation::init(activation.seq, activation.ts, input.commitment(), true);
    let mut moved = vec![engine.lodged_now().len()];
    while continuation.halted().is_none() {
        engine = copy(&engine);
        continuation = Continuation::decode(&continuation.encode()).expect("a continuation decodes");
        continuation = engine.step(continuation, &input).expect("the unit runs").0;
        moved.push(engine.lodged_now().len());
    }
    assert_eq!(moved.first(), Some(&0), "no part has a leaf of its own under V122");
    assert_eq!(moved.last(), Some(&parts), "{moved:?}");
    assert!(moved.windows(2).all(|pair| pair[1] == pair[0] || pair[1] == pair[0] + 1), "one a unit: {moved:?}");
    assert_eq!(engine.state_root(), h.engine.state_root(), "unit by unit to the whole activation's root");
    h.price(BTC, "100500");
    let proved = prove_log(&h.log, |_| {});
    assert_eq!(proved.activation, 0, "every unit of the activation proves from its witness: {proved:?}");
}

// ── Helpers ──

/// Announces the option limits of an `OptionConfig` in a parameter notice, and sets them once the notice takes effect.
/// The helper then lists a call on BTC and one on ETH, and sets the surface of each option's expiry.
fn with_surfaces(h: &mut Harness) {
    let options = OptionConfig {
        min_vol: f("0.2"),
        max_vol: f("3"),
        max_skew: f("2"),
        max_curvature: f("10"),
        max_level_step: f("0.1"),
        surface_ttl_ms: 600_000,
        max_series: 2,
    };
    let at = h.ts + NOTICE_MS;
    h.operator_admin(AdminCommand::AnnounceParams(ParamsNotice {
        options: Some(options),
        effective_at: at,
        ..ParamsNotice::default()
    }));
    h.advance_to(at);
    let named = ProtocolParams { options: Some(options), ..h.engine.params().expect("parameters").clone() };
    h.operator_admin(AdminCommand::SetParams(named));
    h.price(BTC, "100000");
    h.price(ETH, "3000");
    let expiry = Utc.timestamp_millis_opt(h.ts + 30 * 86_400_000).single().expect("a time");
    for (id, underlying, strike) in [(900, BTC, "100000"), (901, ETH, "3000")] {
        let spec = market(id, &format!("OPT-{id}"), AssetClass::Crypto, Schedule::AlwaysOpen, 1_000);
        let spec = MarketSpec {
            spread_tiers: tenths(&[(Some(1_000_000), 10), (Some(5_000_000), 20), (None, 50)]),
            option: Some(OptionSpec { underlying, kind: OptionKind::Call, strike: f(strike), expiry }),
            ..spec
        };
        h.operator_admin(AdminCommand::UpsertMarket(spec));
        let surface = SurfaceChange { underlying, expiry, level: f("0.6"), skew: f("0"), curvature: f("0") };
        h.operator_admin(AdminCommand::SetOptionSurface(surface));
    }
}

/// Returns the parts with leaves of their own that `witness` gives. `engine` is the state before the witness's unit.
fn given(engine: &Engine, witness: &Witness) -> BTreeSet<Lodging> {
    let held = engine.lodged_now().into_iter().filter(|(_, holder)| *holder).map(|(part, _)| part);
    held.filter(|part| !witness.lodged_left().contains(part)).collect()
}

/// Proves `unit` with `Builder::prove`, starting from a witness that gives what `keep` lists. Returns the witness that
/// the step took, with its outcome. The builder adds each key off the witness's paths, each account read unlisted and
/// each account entry that the unit reads. Only a part that `keep` leaves out can therefore end the step.
fn widened(unit: &Unit<'_>, keep: &Keep) -> Result<(Witness, Outcome), WitnessError> {
    let lists = [unit.list.to_vec(), Vec::new()];
    Builder::new(unit.engine).prove(unit.continuation, unit.input, lists, keep.clone())
}

/// Leaves a parameter notice and a listing notice pending, adopts a ceiling that binds a listing, and records a
/// benchmark's dated rate.
fn hold_every_part(h: &mut Harness) {
    let closeout = h.engine.params().expect("parameters").closeout_level_bps;
    let notice =
        ParamsNotice { closeout_level_bps: Some(closeout), effective_at: h.ts + NOTICE_MS, ..Default::default() };
    h.operator_admin(AdminCommand::AnnounceParams(notice));
    let markup = h.engine.markets()[&ETH].spec.financing.markup_bps + 1;
    h.operator_admin(AdminCommand::AnnounceMarkup { market: ETH, markup_bps: markup, effective_at: h.ts + NOTICE_MS });
    let source =
        |name: &str| ListedSource { name: name.into(), product: "SOL-USD".into(), contracts: Default::default() };
    let sources = vec![source("venue0"), source("venue1")];
    let listing = MarketSpec { id: 7, symbol: "SOL-USD".into(), sources, ..h.engine.markets()[&ETH].spec.clone() };
    let adoption = AdminCommand::AdoptCloseSpreadCeiling {
        market: 7,
        max_close_spread_bps: 30,
        effective_at: h.ts + NOTICE_MS,
        listing: Some(listing),
    };
    h.operator_admin(adoption);
    assert!(h.engine.pending_ceiling().is_some(), "the adoption waits");
    let as_of = h.engine.benchmark_date(h.ts);
    let rate = BenchmarkRate { benchmark: "SOFR".into(), effective_date: as_of, annual_rate: f("0.043") };
    let rates = BenchmarkBatch { as_of, checked: ["SOFR".to_owned()].into(), rates: vec![rate] };
    h.operator_admin(AdminCommand::SetBenchmarkRates(rates));
}

/// Returns a change to the engine's encoding that alters `part`'s value and nothing else.
fn forgery(part: &Lodging) -> Box<dyn FnOnce(&mut Value)> {
    let grid = json!({ "groups": [{ "name": "G", "floor_share_bps": 5_000, "max_floor_share_bps": 10_000,
        "members": [{ "market": BTC, "loading": "1", "residual_shock_bps": 20, "max_residual_shock_bps": 80 }] }] });
    let bands = json!([{ "up_to": "0", "bps": 100 }]);
    // Removes the first entry of the inner map at `path`.
    let first_out = |path: String| {
        Box::new(move |engine: &mut Value| {
            let map = engine.pointer_mut(&path).and_then(Value::as_object_mut).expect("an inner map");
            let first = map.keys().next().cloned().expect("an entry");
            map.remove(&first);
        }) as Box<dyn FnOnce(&mut Value)>
    };
    match part.clone() {
        Lodging::ParamsBinaries => {
            Box::new(|engine| drop(engine["params"].as_object_mut().map(|p| p.remove("binaries"))))
        }
        Lodging::ParamsGrid => Box::new(move |engine| engine["params"]["portfolio_grid"] = grid),
        Lodging::ParamsNotice => Box::new(|engine| {
            let at = &mut engine["operator_bounds"]["notice"]["effective_at"];
            *at = (at.as_i64().expect("a time") + 1).into();
        }),
        Lodging::LaunchGrid => Box::new(move |engine| engine["operator_bounds"]["launch_grid"] = grid),
        Lodging::CeilingListing => Box::new(|engine| engine["pending_ceiling"]["listing"]["symbol"] = json!("FORGED")),
        Lodging::Restrictions => Box::new(move |engine| {
            let limit = json!({ "kind": "market", "market": BTC, "margin_tiers": bands });
            let restriction = json!({ "limit": limit, "command_hash": format!("0x{:064x}", 1), "expires_at": 1 });
            engine["governance"]["restrictions"] = json!({ "0": restriction });
        }),
        Lodging::MarketBaselines => Box::new(move |engine| {
            let baseline = json!({ "margin_tiers": bands, "house_cap_bps": 1_000, "house_cap_floor": "0" });
            engine["governance"]["market_baselines"] = json!({ BTC.to_string(): baseline });
        }),
        Lodging::Surfaces(market) => first_out(format!("/options/{market}")),
        Lodging::Windows(market) => first_out(format!("/binaries/windows/{market}")),
        Lodging::Level(market) => Box::new(move |engine| {
            let level = &mut engine["binaries"]["levels"][market.to_string()]["level_bps"];
            *level = (level.as_i64().expect("a level") + 1).into();
        }),
        Lodging::History(name) => first_out(format!("/benchmark_history/{name}")),
        Lodging::ListingNotice(market) => Box::new(move |engine| {
            let at = &mut engine["operator_bounds"]["markups"][market.to_string()]["effective_at"];
            *at = (at.as_i64().expect("a time") + 1).into();
        }),
    }
}
