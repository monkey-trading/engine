//! An activation as the steps of its migration (`MigrationStep`). The latest reference log activates every version in
//! turn over its session's state; each activation replays unit by unit to the whole replay's events, roots and entry
//! digests, and every step that walks a population takes one member a unit. A continuation naming a migration no unit
//! resumes from is refused.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use common::micro::{entry_digest, step_through};
use common::reference::ReferenceEntry;
use engine_core::Engine;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation, MigrationStep, StepError};
use engine_core::protocol::ProtocolVersion;
use serde_json::Value;

/// Each step that walks a population, the version whose activation runs it and the collection it walks, by its place
/// in the engine's encoding. The walks over the derived receipt indexes, `V38`'s and `V77`'s first, are left out, as
/// nothing encodes them.
const WALKS: [(MigrationStep, ProtocolVersion, &str); 28] = {
    use MigrationStep as S;
    use ProtocolVersion as V;
    [
        (S::TerminalHolds, V::V26, "/deposits"),
        (S::TerminalConflicts, V::V26, "/deposits"),
        (S::StakedTotal, V::V90, "/staked"),
        (S::QueuedMarkouts, V::V11, "/markouts"),
        (S::SessionQuotes, V::V21, "/markets"),
        (S::DivergenceShares, V::V13, "/markets"),
        (S::WithdrawalCash, V::V22, "/accounts"),
        (S::IntroductionBudgets, V::V42, "/session_keys"),
        (S::StressFloors, V::V46, "/markets"),
        (S::StressLevels, V::V46, "/markets"),
        (S::ExitHolds, V::V77, "/held_deposits"),
        (S::PendingRecords, V::V91, "/pending_deposits"),
        (S::HeldRecords, V::V91, "/held_deposits"),
        (S::LaunchBands, V::V52, "/markets"),
        (S::ScoreMarkouts, V::V54, "/markouts"),
        (S::MarkoutFloors, V::V54, "/markets"),
        (S::ToxicityScores, V::V54, "/accounts"),
        (S::BoundListings, V::V58, "/operator_bounds/proposed_listings"),
        (S::MarkoutIntervals, V::V63, "/markout_spreads"),
        (S::HoldClocks, V::V55, "/accounts"),
        (S::OpeningLots, V::V59, "/accounts"),
        (S::WeekendCloses, V::V60, "/markets"),
        (S::PriceRuleBounds, V::V76, "/markets"),
        (S::LevelDistances, V::V79, "/markets"),
        (S::LevelListings, V::V79, "/operator_bounds/proposed_listings"),
        (S::GuaranteedStops, V::V97, "/markets"),
        (S::OwnerStanding, V::V98, "/sub_accounts"),
        (S::KnockOuts, V::V103, "/markets"),
    ]
};

/// Every activation of the latest reference log replays unit by unit, each unit resumed from the continuation's
/// encoding on an engine whose transient fields were dropped and rebuilt, to the whole replay's events, root and entry
/// digest; and each walk of one that applies takes one member of its population a unit, no unit starting at a step
/// that walks nothing.
#[test]
fn every_activation_walks_its_populations_one_member_a_unit() {
    let (mut whole, mut stepped) = (Engine::new(), Engine::new());
    let mut walked: BTreeMap<MigrationStep, u64> = BTreeMap::new();
    for entry in latest_reference_log() {
        let sequenced = &entry.sequenced;
        let Some(to) = activation(&sequenced.cmd) else {
            whole.apply(sequenced).expect("in sequence");
            stepped.apply(sequenced).expect("in sequence");
            continue;
        };
        let (from, before) = (whole.protocol_version(), encoded(&whole));
        let events = whole.apply(sequenced).expect("in sequence");
        let units = step_through(&mut stepped, sequenced, None, true, true);
        let by_step = &units.migration_units;
        let seq = sequenced.seq;
        assert_eq!(units.events, events, "seq {seq}");
        assert_eq!(stepped.state_root(), whole.state_root(), "seq {seq}");
        assert_eq!(units.digest, entry_digest(sequenced, &events, None, true), "seq {seq}");
        if !events.contains(&Event::AdminApplied) {
            continue;
        }
        for (step, units) in by_step {
            assert!(WALKS.iter().any(|(walk, _, _)| walk == step) || is_uncounted_walk(*step), "seq {seq}: {step:?}");
            *walked.entry(*step).or_default() += units;
        }
        for (step, version, collection) in WALKS {
            let crossed = from < version && to >= version;
            let staking = step != MigrationStep::StakedTotal || !before["staking"].is_null();
            let expected = if crossed && staking { entries(before.pointer(collection)) } else { 0 };
            assert_eq!(by_step.get(&step).copied().unwrap_or(0), expected, "seq {seq}: {step:?} over {collection}");
        }
    }
    // The session populates the walks that matter most: the accounts, the markets and the session keys.
    for step in [MigrationStep::WithdrawalCash, MigrationStep::IntroductionBudgets, MigrationStep::LaunchBands] {
        assert!(walked.get(&step).is_some_and(|units| *units > 1), "{step:?} walked {walked:?}");
    }
}

/// Every activation of the latest reference log reaches the whole replay's root with a root taken after each of its
/// units on an engine that keeps its tree between them: such a root hashes the changes made so far under the version
/// before, which the version after may encode otherwise, as `V55`'s open times are.
#[test]
fn every_activation_reaches_its_root_with_a_root_taken_after_each_unit() {
    let (mut whole, mut stepped) = (Engine::new(), Engine::new());
    let mut rooted = 0;
    for entry in latest_reference_log() {
        let sequenced = &entry.sequenced;
        whole.apply(sequenced).expect("in sequence");
        if activation(&sequenced.cmd).is_none() {
            stepped.apply(sequenced).expect("in sequence");
            continue;
        }
        let input = CommandInput::new(sequenced.clone(), None);
        let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), true);
        while continuation.halted().is_none() {
            continuation = stepped.step(continuation, &input).expect("a unit").0;
            stepped.state_root();
            rooted += 1;
        }
        assert_eq!(stepped.state_root(), whole.state_root(), "seq {}", sequenced.seq);
    }
    assert!(rooted > 0, "the log activates versions");
}

/// Each case is refused before it changes anything: the reference log's `V22` activation, which applies in its
/// command's dispatch, stopped inside its walk of the accounts and edited.
#[test]
fn a_continuation_naming_a_migration_no_unit_resumes_from_is_refused() {
    let entries = latest_reference_log();
    let at = entries
        .iter()
        .position(|entry| activation(&entry.sequenced.cmd) == Some(ProtocolVersion::V22))
        .expect("the log activates V22");
    let mut engine = Engine::new();
    entries[..at].iter().for_each(|entry| drop(engine.apply(&entry.sequenced).expect("in sequence")));
    let sequenced = &entries[at].sequenced;
    let input = CommandInput::new(sequenced.clone(), None);
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), true);
    // The second unit of the walk: the first account summed and its successor next.
    while continuation.migration_step() != Some(MigrationStep::WithdrawalCash) {
        assert!(continuation.halted().is_none(), "the activation reaches its walk of the accounts");
        continuation = engine.step(continuation, &input).expect("a unit").0;
    }
    let walking = serde_json::to_value(Continuation::decode(&continuation.encode()).unwrap()).unwrap();
    let root = engine.state_root();
    let altered = |edit: &dyn Fn(&mut Value)| {
        let mut value = walking.clone();
        edit(&mut value);
        Continuation::decode(&serde_json::to_vec(&value).unwrap()).expect("it decodes")
    };
    let cases: [Edit<'_>; 9] = [
        ("a migration in a phase its command does not apply it in", &|value| {
            value["program"]["frames"][0]["phase"] = "early".into();
        }),
        ("a migration to another version than its command names", &|value| {
            value["migration"]["to"] = "v23".into();
        }),
        ("a migration from another version than the one in force", &|value| {
            value["migration"]["from"] = "v20".into();
        }),
        ("a walk's cursor of another kind than its step walks", &|value| {
            value["migration"]["member"] = serde_json::json!({ "market": 1 });
        }),
        ("a value carried past the step that reads it", &|value| {
            value["migration"]["carried"]["widest"] = 5.into();
        }),
        ("a payout capacity summed near overflow", &|value| {
            value["migration"]["carried"]["withdrawal_cash"] = "100000000000000000000000000000".into();
        }),
        ("a distribution reserve carried by an activation that does not cross V31", &|value| {
            value["migration"]["carried"]["distribution_cash"] = "1".into();
        }),
        ("a migration at a step no unit ends inside", &|value| {
            value["migration"] = serde_json::json!({ "from": "v21", "to": "v22", "step": "checks" });
        }),
        ("a walk the activation does not run", &|value| {
            value["migration"] = serde_json::json!({ "from": "v21", "to": "v22", "step": "hold_clocks" });
        }),
    ];
    for (case, edit) in cases {
        assert_eq!(engine.step(altered(edit), &input).map(|(_, report)| report), Err(StepError::Malformed), "{case}");
        assert_eq!(engine.state_root(), root, "{case} changes nothing");
    }
    // A later command that is no admin command activates nothing, so no migration of it resumes.
    let later = at + entries[at..].iter().position(|entry| !is_admin(&entry.sequenced.cmd)).expect("a later command");
    let next = &entries[later].sequenced;
    let mut tail = Engine::new();
    entries[..later].iter().for_each(|entry| drop(tail.apply(&entry.sequenced).expect("in sequence")));
    let next_input = CommandInput::new(next.clone(), None);
    let mut foreign =
        serde_json::to_value(Continuation::init(next.seq, next.ts, next_input.commitment(), true)).unwrap();
    foreign["read"] = next_input.chunks().into();
    foreign["program"]["frames"] = serde_json::json!([{ "phase": "dispatch" }]);
    foreign["migration"] = serde_json::json!({ "from": "v22", "to": "v23", "step": "withdrawal_cash" });
    let foreign = Continuation::decode(&serde_json::to_vec(&foreign).unwrap()).expect("it decodes");
    let refused = tail.step(foreign, &next_input).map(|(_, report)| report);
    assert_eq!(refused, Err(StepError::Malformed), "a migration of a command that activates nothing");
    // The walk itself resumes.
    engine.step(continuation, &input).expect("the walk's next unit");
}

/// `V115`'s activation starts the sessions' refresh time at its stamp where no refresh has set it, whole and unit by
/// unit: the reference log's, over its state with that time taken away.
#[test]
fn the_v115_activation_starts_the_sessions_refresh_where_none_has() {
    let (engine, sequenced) = before_activation(ProtocolVersion::V115);
    let mut value = encoded(&engine);
    value.as_object_mut().expect("an engine encodes as an object").remove("sessions_at");
    let decode = || {
        let mut engine: Engine = serde_json::from_value(value.clone()).expect("an engine decodes");
        engine.restore_indexes();
        engine
    };
    let (mut whole, mut stepped) = (decode(), decode());
    let events = whole.apply(&sequenced).expect("in sequence");
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    let units = step_through(&mut stepped, &sequenced, None, true, true);
    assert_eq!(units.events, events);
    assert_eq!(stepped.state_root(), whole.state_root());
    for engine in [&whole, &stepped] {
        assert_eq!(encoded(engine)["sessions_at"], serde_json::json!(sequenced.ts));
    }
}

// ── Helpers ──

/// The engine the latest reference log leaves right before it activates `version`, and that activation.
fn before_activation(version: ProtocolVersion) -> (Engine, Sequenced) {
    let entries = latest_reference_log();
    let at = entries
        .iter()
        .position(|entry| activation(&entry.sequenced.cmd) == Some(version))
        .unwrap_or_else(|| panic!("the log activates {version:?}"));
    let mut engine = Engine::new();
    entries[..at].iter().for_each(|entry| drop(engine.apply(&entry.sequenced).expect("in sequence")));
    (engine, entries[at].sequenced.clone())
}

/// A named change to a continuation's JSON encoding.
type Edit<'a> = (&'a str, &'a dyn Fn(&mut Value));

/// The version an activation names, as the node sequences it or as a passed vote applies it.
fn activation(cmd: &Command) -> Option<ProtocolVersion> {
    let admin = match cmd {
        Command::Admin(admin) => admin,
        Command::ApplyProposal(voted) => &voted.command,
        _ => return None,
    };
    match admin {
        AdminCommand::ActivateProtocol { version } | AdminCommand::ActivateCustodyFinality { version, .. } => {
            Some(*version)
        }
        _ => None,
    }
}

/// Whether `step` walks what `WALKS` leaves out: the credited references, which only an activation starting deposit
/// finality outside the custody finality activation walks, and the derived receipt indexes.
fn is_uncounted_walk(step: MigrationStep) -> bool {
    matches!(step, MigrationStep::LegacyCredits | MigrationStep::DuplicateReceipts | MigrationStep::ExitCredits)
}

/// Whether `cmd` is an admin command, signed or not or as a vote applies it.
fn is_admin(cmd: &Command) -> bool {
    matches!(cmd, Command::Admin(_) | Command::SignedAdmin(_) | Command::ApplyProposal(_))
}

/// The engine's encoding.
fn encoded(engine: &Engine) -> Value {
    serde_json::to_value(engine).expect("an engine encodes")
}

/// The entries of a collection's encoding: none for one left out while empty.
fn entries(collection: Option<&Value>) -> u64 {
    match collection {
        Some(Value::Object(map)) => map.len() as u64,
        Some(Value::Array(list)) => list.len() as u64,
        _ => 0,
    }
}

/// The latest version's reference log, which activates every version in turn.
fn latest_reference_log() -> Vec<ReferenceEntry> {
    let name = format!("{:?}.jsonl", ProtocolVersion::LATEST).to_lowercase();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/reference").join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.lines().map(|line| serde_json::from_str(line).expect("a reference entry")).collect()
}
