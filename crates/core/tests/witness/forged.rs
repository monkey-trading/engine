//! Forged witnesses: each changes one thing an honest witness gives, through the bytes a side posts, and the step
//! refuses it by the check that thing breaks.

use engine_core::command::{Command, Sequenced};
use engine_core::eip712::B256;
use engine_core::machine::{CommandInput, Continuation};
use engine_core::merkle::{account_key, market_key};
use engine_core::notes::NOTES_MARKET;
use engine_core::witness::{Builder, Keep, Listed, Part, Witness, WitnessError};
use serde_json::{Value, json};

use super::*;

#[test]
fn a_forged_witness_is_refused_by_the_check_it_breaks() {
    let (mut h, owner) = family_session(ProtocolVersion::LATEST);
    let other = Client::new(9).account;
    // The session's trail has fired; the owner, `funded_at`'s client, adds to its BTC short with a trail.
    open_with(&mut h, &Client::new(1), BTC, Side::Sell, "0.02", "99000", trailing(None, Some(100)));
    assert!(h.engine.accounts()[&owner].levels[&BTC].trail.is_some(), "the owner trails BTC");
    let lists = [vec![Listed::Account(owner)], vec![Listed::Account(other)]];
    let (honest, outcome, input) = next_tick(&mut h, lists);
    let (header, engine, markets, part) = sections(&honest);
    assert_eq!(
        joined(&header, &engine, &markets, &part).step(&input).unwrap().claim,
        outcome.claim,
        "an honest round trip"
    );
    let step = |header: &Value, engine: &Value, part: &[u8]| joined(header, engine, &markets, part).step(&input).err();
    let (owner_key, other_key) = (address(owner), address(other));

    let mut flipped = Vec::new();
    altered(&Part::decode(&part, &mut 0).unwrap()).encode(&mut flipped);
    assert_eq!(step(&header, &engine, &flipped), Some(WitnessError::Root), "a leaf in the part");
    let mut forged = header.clone();
    forged["claim"]["root"] = json!(format!("0x{}", "11".repeat(32)));
    assert_eq!(step(&forged, &engine, &part), Some(WitnessError::Root), "the claim's root");
    let mut forged = header.clone();
    forged["claim"]["continuation"] = json!(format!("0x{}", "22".repeat(32)));
    assert_eq!(step(&forged, &engine, &part), Some(WitnessError::Continuation), "the claim's continuation");

    let mut forged = engine.clone();
    forged["accounts"][&owner_key]["balance"] = json!("1");
    assert_eq!(step(&header, &forged, &part), Some(WitnessError::LeafMismatch(account_key(owner))), "a balance");
    let forged = honest.with_market(BTC, |market| market.holders += 1).expect("the witness gives BTC");
    assert_eq!(forged.step(&input).err(), Some(WitnessError::LeafMismatch(market_key(BTC))), "a holder count");
    let mut forged = header.clone();
    let accounts = forged["given"]["sets"]["accounts"].as_u64().unwrap();
    forged["given"]["sets"]["accounts"] = json!(accounts + 1);
    assert!(matches!(step(&forged, &engine, &part), Some(WitnessError::LeafMismatch(_))), "a committed size");
    // A CFD position and a bet share the position leaf, so each must name a market of its own kind.
    let mut forged = engine.clone();
    forged["accounts"][&owner_key]["binaries"] = json!({ "1": { "entry": "0.5", "qty": "1" } });
    assert!(matches!(step(&header, &forged, &part), Some(WitnessError::Malformed(_))), "a bet at a CFD market");
    let mut forged = engine.clone();
    forged["accounts"][&owner_key]["positions"][NOTES_MARKET.to_string()] = json!({ "entry": "1", "qty": "1" });
    assert!(matches!(step(&header, &forged, &part), Some(WitnessError::Malformed(_))), "a position at the notes");
    let mut forged = header.clone();
    forged["lists"][1] = json!([]);
    assert_eq!(step(&forged, &engine, &part), Some(WitnessError::Unlisted(other)), "an account no list names");
    assert!(engine["accounts"][&other_key].is_object(), "the unlisted account is still given");

    // Entries no leaf binds: levels and an open time where the account holds no position, and a trailing stop
    // carrying the guarantee that the levels leaf leaves out of its hash.
    let trailed = engine["accounts"][&owner_key]["levels"]["1"].clone();
    assert!(trailed["trail"].is_object(), "the owner trails BTC: {trailed}");
    let mut forged = engine.clone();
    forged["accounts"][&owner_key]["levels"]["999"] = trailed.clone();
    assert!(matches!(step(&header, &forged, &part), Some(WitnessError::Malformed(_))), "levels with no position");
    let mut forged = engine.clone();
    forged["accounts"][&owner_key]["opened_at"]["999"] = json!(1);
    assert!(matches!(step(&header, &forged, &part), Some(WitnessError::Malformed(_))), "an open time, no position");
    let mut forged = engine.clone();
    forged["accounts"][&owner_key]["levels"]["1"]["guaranteed_stop"] = json!(true);
    assert!(matches!(step(&header, &forged, &part), Some(WitnessError::Malformed(_))), "a guaranteed trail");
    let mut forged = engine.clone();
    forged["accounts"][&owner_key]["levels"]["1"]["premium_tenth_bps"] = json!(5);
    assert!(matches!(step(&header, &forged, &part), Some(WitnessError::Malformed(_))), "a trail's premium");
    // A guaranteed stop's rate and its sequence hash alike when one stands in for the other, so every levels
    // carries its sequence.
    let mut forged = engine.clone();
    let levels = forged["accounts"][&owner_key]["levels"]["1"].as_object_mut().unwrap();
    assert!(levels.remove("sequence").is_some(), "the trail carries its sequence");
    assert!(matches!(step(&header, &forged, &part), Some(WitnessError::Malformed(_))), "levels with no sequence");
}

#[test]
fn a_position_written_at_a_note_holdings_leaf_is_refused() {
    let mut h = governed(ProtocolVersion::LATEST, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    let lp = holder(&mut h, 0x80, "10");
    subscribe(&mut h, &lp, "10");
    let (honest, outcome, input) = next_tick(&mut h, [vec![Listed::Account(lp.account)], Vec::new()]);
    let (header, engine, markets, part) = sections(&honest);
    assert_eq!(
        joined(&header, &engine, &markets, &part).step(&input).unwrap().claim,
        outcome.claim,
        "an honest round trip"
    );
    let mut forged = engine.clone();
    let positions = &mut forged["accounts"][&address(lp.account)]["positions"];
    if positions.is_null() {
        *positions = json!({});
    }
    positions[NOTES_MARKET.to_string()] = json!({ "entry": "1", "qty": "1" });
    let refused = joined(&header, &forged, &markets, &part).step(&input).err();
    assert!(
        matches!(refused, Some(WitnessError::Malformed(_))),
        "a position hidden behind a note holding: {refused:?}"
    );
}

/// A witness of a state before `V116` is refused by its version, whatever else it gives.
#[test]
fn a_witness_of_a_state_before_v116_is_refused_by_its_version() {
    let (mut h, _) = family_session(ProtocolVersion::LATEST);
    let (honest, outcome, input) = next_tick(&mut h, [Vec::new(), Vec::new()]);
    let (header, engine, markets, part) = sections(&honest);
    assert_eq!(
        joined(&header, &engine, &markets, &part).step(&input).unwrap().claim,
        outcome.claim,
        "an honest round trip"
    );
    let mut forged = engine.clone();
    forged["protocol_version"] = json!("v112");
    assert_eq!(
        joined(&header, &forged, &markets, &part).step(&input).err(),
        Some(WitnessError::Version("V112".to_owned())),
        "a state under V112"
    );
}

/// Where an account trails a market, a witness that leaves the market's peaks out cannot decide them.
#[test]
fn a_witness_that_leaves_out_the_peaks_of_a_trailed_market_is_undecided() {
    let (mut h, owner) = family_session(ProtocolVersion::LATEST);
    open_with(&mut h, &Client::new(1), BTC, Side::Sell, "0.02", "99000", trailing(None, Some(100)));
    assert!(h.engine.accounts()[&owner].levels[&BTC].trail.is_some(), "the owner trails BTC");
    let (honest, outcome, input) = next_tick(&mut h, [vec![Listed::Account(owner)], Vec::new()]);
    let (header, engine, markets, part) = sections(&honest);
    assert_eq!(
        joined(&header, &engine, &markets, &part).step(&input).unwrap().claim,
        outcome.claim,
        "an honest round trip"
    );
    let peaks = header["given"]["peaks"].as_array().expect("the witness lists peaks").clone();
    assert!(peaks.contains(&json!(BTC)), "the witness gives BTC's peaks: {peaks:?}");
    // The market's peaks are emptied in the markets given too, so only the account's trail says they are needed.
    let emptied = honest.with_market(BTC, |market| market.trail_peaks = Default::default()).expect("BTC is given");
    let (_, _, emptied, _) = sections(&emptied);
    let mut left_out = header.clone();
    left_out["given"]["peaks"] = json!(peaks.into_iter().filter(|id| *id != json!(BTC)).collect::<Vec<_>>());
    assert_eq!(
        joined(&left_out, &engine, &emptied, &part).step(&input).err(),
        Some(WitnessError::Undecided(engine_core::merkle::trail_peaks_key(BTC))),
        "a trailed market with its peaks left out"
    );
    // Left out of the witness but held in the markets given, the peaks are refused as both given and left out.
    let mut held = header.clone();
    held["given"]["peaks"] = left_out["given"]["peaks"].clone();
    assert!(matches!(joined(&held, &engine, &markets, &part).step(&input).err(), Some(WitnessError::Malformed(_))));
}

/// A price unit that reads a market's trailing-stop peaks which the witness leaves out ends with the panic
/// `Missing::Peaks`, so no claim is reached that the whole engine would not reach.
#[test]
fn a_price_unit_that_reads_peaks_its_witness_leaves_out_ends_the_step() {
    use engine_core::witness::Missing;
    let (mut h, _, _) = funded_at(ProtocolVersion::LATEST);
    h.advance(1_000);
    h.price(BTC, "100500");
    let (mut ended, mut units) = (0, 0);
    let proved = prove_log(&h.log, |unit| {
        let (mut header, engine, markets, part) = sections(unit.witness);
        let Some(peaks) = header["given"]["peaks"].as_array().cloned() else { return };
        if !peaks.contains(&json!(BTC)) {
            return;
        }
        units += 1;
        header["given"]["peaks"] = json!(peaks.into_iter().filter(|id| *id != json!(BTC)).collect::<Vec<_>>());
        let forged = joined(&header, &engine, &markets, &part);
        match catch_unwind(AssertUnwindSafe(|| forged.step(unit.input))) {
            Err(payload) => {
                assert_eq!(payload.downcast_ref::<Missing>(), Some(&Missing::Peaks(BTC)), "the panic's payload");
                ended += 1;
            }
            Ok(Ok(outcome)) => assert_eq!(outcome.claim, unit.outcome.claim, "a unit that reads no peaks"),
            Ok(Err(refused)) => panic!("a refusal where the step should run or end: {refused}"),
        }
    });
    assert!(proved.sparse > 0 && units > 0, "{proved:?}, {units} units gave BTC's peaks");
    assert!(ended > 0, "no price unit read the peaks the witness left out ({units} units)");
}

/// Each allocation unit of a MONKEY period close takes the weight its witness gives once its path reaches the
/// accumulator the continuation holds: a weight forged in any part is refused, and so is a witness that gives none or
/// gives another place's genuine weight.
#[test]
fn a_period_close_weight_the_witness_forges_or_leaves_out_is_refused() {
    use engine_core::machine::StepError;
    let h = emission_close();
    let mut allocations: Vec<(Sections, CommandInput)> = Vec::new();
    prove_log(&h.log, |unit| {
        let (header, engine, markets, part) = sections(unit.witness);
        let step = |header: &Value| {
            catch_unwind(AssertUnwindSafe(|| joined(header, &engine, &markets, &part).step(unit.input)))
        };
        let (phase, weight) = (unit.outcome.report.phase, &header["given"]["weight"]);
        if weight.is_null() {
            // A weight given where no period closes.
            let closed = unit.continuation.frames()[0].phase > Phase::EmissionClose;
            if let Some(((given, ..), _)) = allocations.last().filter(|_| closed) {
                let mut forged = header.clone();
                forged["given"]["weight"] = given["given"]["weight"].clone();
                assert_eq!(step(&forged).expect("a refusal").err(), Some(WitnessError::Weight), "at {phase:?}");
            }
            return;
        }
        assert_eq!(phase, Phase::EmissionAllocate, "only an allocation unit is given a weight");
        let at = weight["at"].as_u64().expect("the weight's place");
        let mut forgeries = Vec::new();
        for (field, value) in [
            ("at", json!(at + 1)),
            ("account", json!(format!("0x{}", "ee".repeat(20)))),
            ("weight", json!("12345.678")),
            ("siblings", json!(weight["siblings"].as_array().unwrap()[1..])),
        ] {
            let mut forged = header.clone();
            forged["given"]["weight"][field] = value;
            forgeries.push((field, forged));
        }
        let mut forged = header.clone();
        forged["given"]["weight"]["siblings"][0] = json!(format!("0x{}", "33".repeat(32)));
        forgeries.push(("a sibling", forged));
        for (what, forged) in forgeries {
            assert_eq!(step(&forged).expect("a refusal").err(), Some(WitnessError::Weight), "{what} at {at}");
        }
        let mut left_out = header.clone();
        left_out["given"].as_object_mut().unwrap().remove("weight");
        let refused = step(&left_out).expect("a refusal").err();
        assert_eq!(refused, Some(WitnessError::Step(StepError::Unweighed)), "no weight given at {at}");
        allocations.push(((header.clone(), engine.clone(), markets.clone(), part.clone()), unit.input.clone()));
    });
    assert_eq!(allocations.len(), 5, "every account that lost is allocated in a unit of its own");
    // Every weight proves against every allocation unit's accumulator, so the step reads it at its own place alone.
    for (unit, ((header, engine, markets, part), input)) in allocations.iter().enumerate() {
        for other in
            [unit.checked_sub(1), Some(unit + 1).filter(|next| *next < allocations.len())].into_iter().flatten()
        {
            let mut forged = header.clone();
            forged["given"]["weight"] = allocations[other].0.0["given"]["weight"].clone();
            let refused = joined(&forged, engine, markets, part).step(input).err();
            assert_eq!(refused, Some(WitnessError::Step(StepError::Unweighed)), "unit {unit} given unit {other}'s");
        }
    }
}

/// A catch-up that reads every pending corporate action, given a witness with one dropped, is refused as incomplete.
#[test]
fn a_witness_missing_a_corporate_action_is_refused_by_the_unit_that_reads_them_all() {
    use engine_core::corporate::{Adjustment, CorporateAction};
    let (mut h, _, _) = funded_at(ProtocolVersion::LATEST);
    let at = h.ts;
    h.price(common::AAPL, "200");
    assert!(h.engine.markets()[&common::AAPL].mark.is_some(), "AAPL has a mark at {at}");
    // A close on a Monday to Thursday at least four days on, and the next day's open.
    use chrono::{Datelike, Weekday};
    let mut day = chrono::DateTime::from_timestamp_millis(at).unwrap().date_naive() + chrono::Days::new(4);
    while matches!(day.weekday(), Weekday::Sat | Weekday::Sun | Weekday::Fri) {
        day = day + chrono::Days::new(1);
    }
    let next = day + chrono::Days::new(1);
    let close = common::ny(day.year(), day.month(), day.day(), 16, 0);
    let open = common::ny(next.year(), next.month(), next.day(), 9, 30);
    let action = |id: &str| CorporateAction {
        id: id.into(),
        market: common::AAPL,
        previous_close: close,
        ex_open: open,
        adjustment: Adjustment::Dividend { gross_per_unit: common::f("0.1"), withholding_rate: common::f("0") },
    };
    let events = h.operate(AdminCommand::ScheduleCorporateAction(action("a")));
    assert!(events.contains(&Event::AdminApplied), "scheduled from {at}: {events:?}");
    h.advance_to(open + 1_000);
    h.cmd(engine_core::command::Command::Tick);
    let mut refused = 0;
    prove_log(&h.log, |unit| {
        for path in unit.witness.members() {
            if path.first().map(String::as_str) != Some("corporate_actions") {
                continue;
            }
            let path: Vec<&str> = path.iter().map(String::as_str).collect();
            let Some(pruned) = unit.witness.without(&path) else { continue };
            if let Ok(Err(WitnessError::Incomplete(collection))) =
                catch_unwind(AssertUnwindSafe(|| pruned.step(unit.input)))
            {
                assert_eq!(collection, "corporate_actions");
                refused += 1;
            }
        }
    });
    assert!(refused > 0, "no unit refused a witness with a corporate action dropped");
}

// ── Helpers ──

/// The honest witness of a `Tick` after `h`'s log for `lists`, with what its first unit gives and its input.
fn next_tick(h: &mut Harness, lists: [Vec<Listed>; 2]) -> (Witness, engine_core::witness::Outcome, CommandInput) {
    h.engine.state_root();
    let seq = h.engine.last_seq().map_or(0, |seq| seq + 1);
    let sequenced = Sequenced { seq, ts: h.ts + 1_000, cmd: Command::Tick };
    let input = CommandInput::new(sequenced.clone(), None);
    let continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), false);
    // The accounts listed whole, so their every entry and market is there to forge.
    let whole_accounts = lists.iter().flatten().filter_map(|listed| match listed {
        Listed::Account(account) => Some(*account),
        Listed::Key { .. } => None,
    });
    let keep = Keep { whole_accounts: whole_accounts.collect(), ..Keep::default() };
    let (witness, outcome) = Builder::new(&h.engine).prove(&continuation, &input, lists, keep).unwrap();
    (witness, outcome, input)
}

/// The records in leaves of their own from `V114` are given whole against the number of them the remaining state
/// commits, each under a key of its own, and the waiting elections only in their epochs' order, which their leaves,
/// keyed by epoch, do not bind.
#[test]
fn a_witness_that_leaves_out_repeats_or_reorders_a_moved_record_is_refused() {
    let mut h = governed(ProtocolVersion::LATEST, "90000000");
    let change = AdminCommand::SetNoteTerms(terms(30_000));
    let events = crate::common::notes::pass(&mut h, 7, false, &change);
    assert!(matches!(events.last(), Some(Event::ProposalScheduled { .. })), "{events:?}");
    assert_eq!(h.engine.daily_turns().sets.len(), 1, "the adopted set is in a leaf of its own");
    let (honest, outcome, input) = next_tick(&mut h, [Vec::new(), Vec::new()]);
    let (header, engine, markets, part) = sections(&honest);
    assert_eq!(
        joined(&header, &engine, &markets, &part).step(&input).unwrap().claim,
        outcome.claim,
        "an honest round trip"
    );
    let step = |engine: &Value| joined(&header, engine, &markets, &part).step(&input).err();
    let mut forged = engine.clone();
    forged["daily_turns"]["sets"] = json!({});
    assert!(matches!(step(&forged), Some(WitnessError::LeafMismatch(_))), "a rotation set left out");
    // The pending change repeated in place of the set keeps the count, and its one leaf binds both copies.
    let pending = engine["governance"]["pending"][0].clone();
    assert!(pending.is_object(), "the scheduled change waits: {}", engine["governance"]);
    forged["governance"]["pending"] = json!([pending.clone(), pending]);
    assert!(matches!(step(&forged), Some(WitnessError::Malformed(_))), "a pending change in place of a set");
    let operator = address(Client::operator().account);
    let election = |epoch: u64| {
        json!({ "epoch": epoch, "candidate": operator, "admin_key": operator, "effective_at": 0,
                "registry_effective_at": 0 })
    };
    let mut forged = engine.clone();
    forged["operator_election"]["waiting"] = json!([election(2), election(1)]);
    assert!(matches!(step(&forged), Some(WitnessError::Malformed(_))), "waiting elections out of their order");
}

/// A binary underlying's launch terms repeated in place of another's keep the count of records in leaves of their own,
/// and one leaf would bind both copies, so the step refuses them.
#[test]
fn a_witness_that_repeats_a_binary_underlyings_launch_terms_is_refused() {
    use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
    use engine_core::params::ProtocolParams;
    let (mut h, _, _) = funded_at(ProtocolVersion::LATEST);
    let binaries = crate::common::binaries::params();
    let due = h.ts + NOTICE_MS;
    let notice =
        ParamsNotice { binaries: Some(Box::new(binaries.clone())), effective_at: due, ..ParamsNotice::default() };
    assert_eq!(h.operate(AdminCommand::AnnounceParams(notice)).last(), Some(&Event::AdminApplied));
    h.advance_to(due);
    let params = ProtocolParams { binaries: Some(binaries).into(), ..h.engine.params().unwrap().clone() };
    assert_eq!(h.operate(AdminCommand::SetParams(params)).last(), Some(&Event::AdminApplied));
    let (honest, outcome, input) = next_tick(&mut h, [Vec::new(), Vec::new()]);
    let (header, engine, markets, part) = sections(&honest);
    assert_eq!(
        joined(&header, &engine, &markets, &part).step(&input).unwrap().claim,
        outcome.claim,
        "an honest round trip"
    );
    let underlyings = engine["binaries"]["launch"]["underlyings"].as_array().expect("launch terms").clone();
    assert!(underlyings.len() >= 2, "two underlyings launched: {underlyings:?}");
    let mut forged = engine.clone();
    forged["binaries"]["launch"]["underlyings"][1] = underlyings[0].clone();
    let refused = joined(&header, &forged, &markets, &part).step(&input).err();
    assert!(matches!(refused, Some(WitnessError::Malformed(_))), "launch terms repeated: {refused:?}");
}

/// A market whose quotes are named `quotes` and `binary` puts `,"quotes":` and `,"binary":` inside its quotes too. A
/// witness that moves the spec's end to the inner `,"quotes":`, keeping where the quotes end, splits the market's JSON
/// into parts that decode as nothing, and a spec that is no spec's does not say whether a market is a binary's, so the
/// step refuses it. Without the `binary` source the spec's end says it names none, and a unit that reads neither part
/// reaches the honest claim.
#[test]
fn a_witness_that_splits_a_markets_spec_where_it_is_no_spec_is_refused() {
    let split = |sources: &[&str]| {
        let (mut h, owner) = family_session(ProtocolVersion::LATEST);
        let quotes = sources.iter().map(|source| common::quote(source, "99500", h.ts)).collect();
        h.cmd(Command::Prices { market: BTC, quotes });
        assert!(h.engine.accounts()[&owner].positions.contains_key(&BTC), "the owner holds a position at BTC");
        let (honest, outcome, input) = next_tick(&mut h, [vec![Listed::Account(owner)], Vec::new()]);
        let (header, engine, markets, part) = sections(&honest);
        assert_eq!(
            joined(&header, &engine, &markets, &part).step(&input).unwrap().claim,
            outcome.claim,
            "an honest round trip with sources {sources:?}"
        );
        let forged = moved_to_inner_quotes(&markets, BTC);
        (joined(&header, &engine, &forged, &part).step(&input), outcome)
    };
    let (refused, _) = split(&["alpha", "binary", "quotes"]);
    assert!(matches!(refused.map(|_| ()), Err(WitnessError::Malformed(reason)) if reason.contains("no spec")));
    let (undecided, outcome) = split(&["alpha", "quotes"]);
    assert_eq!(undecided.expect("the unit reads neither part").claim, outcome.claim, "the honest claim");
}

/// A witness's sections as `Witness::encode` lays them out: its header's JSON, the engine's JSON, its markets' bytes and
/// the part's bytes.
pub(super) type Sections = (Value, Value, Vec<u8>, Vec<u8>);

/// A witness's sections (`Sections`).
pub(super) fn sections(witness: &Witness) -> Sections {
    let bytes = witness.encode();
    let len = |at: usize| usize::try_from(u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())).unwrap();
    let header_end = 8 + len(0);
    let engine_end = header_end + 8 + len(header_end);
    let markets_end = engine_end + 8 + len(engine_end);
    let header = serde_json::from_slice(&bytes[8..header_end]).unwrap();
    let engine = serde_json::from_slice(&bytes[header_end + 8..engine_end]).unwrap();
    (header, engine, bytes[engine_end + 8..markets_end].to_vec(), bytes[markets_end..].to_vec())
}

/// The witness whose sections are `header`, `engine`, `markets` and `part`.
pub(super) fn joined(header: &Value, engine: &Value, markets: &[u8], part: &[u8]) -> Witness {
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

/// `part` with its first leaf's value changed.
pub(super) fn altered(part: &Part) -> Part {
    match part {
        Part::Leaf { key, value } => Part::Leaf { key: *key, value: B256::from(value.0.map(|byte| !byte)) },
        Part::Branch(left, right) if contains_leaf(left) => Part::Branch(Box::new(altered(left)), right.clone()),
        Part::Branch(left, right) => Part::Branch(left.clone(), Box::new(altered(right))),
        other => other.clone(),
    }
}

/// Whether `part` holds a leaf.
fn contains_leaf(part: &Part) -> bool {
    match part {
        Part::Leaf { .. } => true,
        Part::Branch(left, right) => contains_leaf(left) || contains_leaf(right),
        Part::Empty | Part::Opaque { .. } => false,
    }
}

/// `markets` with market `id`'s spec length moved to its quotes' second `,"quotes":`, the quotes' end kept.
fn moved_to_inner_quotes(markets: &[u8], id: u32) -> Vec<u8> {
    split_at_inner_quotes(markets, id).expect("a source named quotes")
}

/// Returns `markets` with market `id`'s spec length moved to the first `,"quotes":` inside its quotes, where its quotes
/// still end. Returns `None` when the section gives no market `id`, or when its quotes contain no `,"quotes":`.
pub(super) fn split_at_inner_quotes(markets: &[u8], id: u32) -> Option<Vec<u8>> {
    const OPENING: &[u8] = b"{\"spec\":";
    const QUOTES: &[u8] = b",\"quotes\":";
    let word = |at: usize| u64::from_le_bytes(markets[at..at + 8].try_into().unwrap());
    let mut at = 8;
    for _ in 0..word(0) {
        let found = u32::from_le_bytes(markets[at..at + 4].try_into().unwrap()) == id;
        // The id, the mark and FX mark, the totals and the quote currency, then the peaks' flag and part.
        at += 4 + 2 * 17 + 2 * 16 + 5;
        let peaks = markets[at] == 1;
        at += 1;
        if peaks {
            at += 8 + usize::try_from(word(at)).unwrap();
        }
        let json_len = usize::try_from(word(at + 16)).unwrap();
        if found {
            let (spec, quotes) = (usize::try_from(word(at)).unwrap(), usize::try_from(word(at + 8)).unwrap());
            let json = &markets[at + 24..at + 24 + json_len];
            let quotes_at = OPENING.len() + spec + QUOTES.len();
            let inner = json[quotes_at..].windows(QUOTES.len()).position(|w| w == QUOTES)? + quotes_at;
            let mut forged = markets.to_vec();
            forged[at..at + 8].copy_from_slice(&((inner - OPENING.len()) as u64).to_le_bytes());
            let end = quotes_at + quotes;
            forged[at + 8..at + 16].copy_from_slice(&((end - inner - QUOTES.len()) as u64).to_le_bytes());
            return Some(forged);
        }
        at += 24 + json_len;
    }
    None
}
