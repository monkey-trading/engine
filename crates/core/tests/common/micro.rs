//! Running a command as micro-steps: from INIT to HALT, each unit resumed from the continuation's encoding, and the
//! entry digest the log's command prefix takes, computed whole; a log or one command run both ways, whole and unit by
//! unit, to the same events, roots and digests.

use std::collections::BTreeMap;

use engine_core::Engine;
use engine_core::command::{Command, Sequenced};
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation, EntryDigest, MigrationStep, Phase, UnitReads};
use engine_core::types::Millis;
use serde::Serialize;

/// What a command did, run unit by unit.
#[derive(Debug)]
pub struct Stepped {
    /// The events the units released, in order.
    pub events: Vec<Event>,
    /// HALT's d.
    pub digest: [u8; 32],
    /// The units from INIT to HALT.
    pub units: u64,
    /// The most entries any one unit read, and that unit's phase and reads.
    pub largest_read: u64,
    pub largest: Option<(Phase, UnitReads)>,
    /// The longest continuation encoding between two units, in bytes.
    pub largest_continuation: usize,
    /// The longest continuation encoding a unit of each phase resumed from, in bytes, drain units left out.
    pub largest_continuation_in: BTreeMap<Phase, usize>,
    /// The phase of each unit but a drain unit, in order.
    pub phases: Vec<Phase>,
    /// The entries each unit but a drain unit read, in order.
    pub reads: Vec<u64>,
    /// The units that only put pending event bytes into the digest.
    pub drains: u64,
    /// The most entries any one unit of each phase read, drain units left out.
    pub largest_read_in: BTreeMap<Phase, u64>,
    /// The units but a drain unit that started at each step of an activation's migration.
    pub migration_units: BTreeMap<MigrationStep, u64>,
    /// Each unit's phase, as its report names it, and whether it only drained, in order.
    pub trace: Vec<(Phase, bool)>,
    /// For the unit that returned to a horizon restore point, its place in the trace and the events kept from before
    /// the point.
    pub restored: Option<(usize, u64)>,
}

impl Stepped {
    /// The units of `phase`, drain units left out.
    pub fn units_in(&self, phase: Phase) -> usize {
        self.phases.iter().filter(|at| **at == phase).count()
    }
}

/// Applies `sequenced`, sealed by `seal`'s encoding, to `engine` unit by unit from INIT to HALT. Each unit resumes
/// from the continuation decoded from its encoding, and, with `rebuild`, from an engine whose every transient field
/// was dropped and rebuilt (`Engine::rebuild_transients`).
pub fn step_through(
    engine: &mut Engine,
    sequenced: &Sequenced,
    seal: Option<Vec<u8>>,
    chunked: bool,
    rebuild: bool,
) -> Stepped {
    let input = CommandInput::new(sequenced.clone(), seal);
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), chunked);
    let mut stepped = Stepped {
        events: Vec::new(),
        digest: [0; 32],
        units: 0,
        largest_read: 0,
        largest: None,
        largest_continuation: 0,
        largest_continuation_in: BTreeMap::new(),
        phases: vec![],
        reads: vec![],
        drains: 0,
        largest_read_in: BTreeMap::new(),
        migration_units: BTreeMap::new(),
        trace: vec![],
        restored: None,
    };
    while continuation.halted().is_none() {
        let encoded = continuation.encode();
        let size = encoded.len();
        stepped.largest_continuation = stepped.largest_continuation.max(size);
        continuation = Continuation::decode(&encoded).expect("a continuation decodes from its encoding");
        if rebuild {
            engine.rebuild_transients();
        }
        let step = continuation.migration_step();
        let report;
        (continuation, report) =
            engine.step(continuation, &input).unwrap_or_else(|e| panic!("seq {}: {e}", sequenced.seq));
        if report.reads.entries() > stepped.largest_read {
            stepped.largest_read = report.reads.entries();
            stepped.largest = Some((report.phase, report.reads.clone()));
        }
        if let Some(kept) = report.restored {
            // The events released after the restore point are undone.
            stepped.events.truncate(kept as usize);
            stepped.restored = Some((stepped.trace.len(), kept));
        }
        stepped.trace.push((report.phase, report.drain));
        if report.drain {
            stepped.drains += 1;
        } else {
            let largest = stepped.largest_read_in.entry(report.phase).or_default();
            *largest = (*largest).max(report.reads.entries());
            let largest = stepped.largest_continuation_in.entry(report.phase).or_default();
            *largest = (*largest).max(size);
            stepped.phases.push(report.phase);
            stepped.reads.push(report.reads.entries());
            step.into_iter().for_each(|step| *stepped.migration_units.entry(step).or_default() += 1);
        }
        stepped.events.extend(report.events);
    }
    stepped.units = continuation.units();
    stepped.digest = continuation.halted().expect("halted").0;
    stepped
}

/// Applies `command` to `h` whole and, from a copy of the engine decoded from its encoding, unit by unit, each unit on
/// an engine whose transient fields were dropped and rebuilt, and checks both give the same events and root: the
/// events.
pub fn cmd_both_ways(h: &mut crate::common::Harness, command: engine_core::command::Command) -> Vec<Event> {
    let mut stepped: Engine =
        serde_json::from_slice(&serde_json::to_vec(&h.engine).expect("encodes")).expect("decodes");
    let events = h.cmd(command);
    let sequenced = h.log.last().expect("applied").clone();
    let units = step_through(&mut stepped, &sequenced, None, true, true);
    assert_eq!(units.events, events, "seq {}", sequenced.seq);
    assert_eq!(stepped.state_root(), h.engine.state_root(), "seq {}", sequenced.seq);
    events
}

/// The entries the largest unit of `stepped` read, collection by collection, and its phase: for a failure's message.
pub fn largest_by_collection(stepped: &Stepped) -> String {
    let Some((phase, reads)) = &stepped.largest else { return "no unit read anything".into() };
    let mut collections: Vec<&str> = reads.reads.iter().map(|read| read.collection).collect();
    collections.dedup();
    collections.sort_unstable();
    collections.dedup();
    let parts: Vec<String> = collections
        .into_iter()
        .map(|collection| {
            let of =
                UnitReads { reads: reads.reads.iter().filter(|read| read.collection == collection).cloned().collect() };
            format!("{collection} {}", of.entries())
        })
        .collect();
    format!("{phase:?}: {}", parts.join(", "))
}

/// Replays `log` whole and unit by unit on fresh engines, each unit from the continuation's encoding on an engine
/// whose transient fields were dropped and rebuilt, checking each command's events, root and entry digest agree.
/// Returns each command's units.
pub fn replay_both_ways(log: &[Sequenced]) -> Vec<Stepped> {
    replay_both_ways_rebuilding(log, true)
}

/// `replay_both_ways`, the stepped engine's transient fields dropped and rebuilt between units with `rebuild`, or
/// kept as the units leave them, as a node replaying a log unit by unit keeps them.
pub fn replay_both_ways_rebuilding(log: &[Sequenced], rebuild: bool) -> Vec<Stepped> {
    let (mut whole, mut stepped) = (Engine::new(), Engine::new());
    log.iter()
        .map(|sequenced| {
            let events = whole.apply(sequenced).expect("in sequence");
            let units = step_through(&mut stepped, sequenced, None, true, rebuild);
            assert_eq!(units.events, events, "seq {}", sequenced.seq);
            assert_eq!(stepped.state_root(), whole.state_root(), "seq {}", sequenced.seq);
            assert_eq!(units.digest, entry_digest(sequenced, &events, None, true), "seq {}", sequenced.seq);
            units
        })
        .collect()
}

/// A fresh engine with `log` applied.
pub fn replayed(log: &[Sequenced]) -> Engine {
    let mut engine = Engine::new();
    log.iter().for_each(|sequenced| drop(engine.apply(sequenced).expect("in sequence")));
    engine
}

/// The entry digest of `sequenced` with `events` and `seal`'s encoding, computed whole over the entry's canonical
/// bytes, as the log's command prefix takes it.
pub fn entry_digest(sequenced: &Sequenced, events: &[Event], seal: Option<&[u8]>, chunked: bool) -> [u8; 32] {
    #[derive(Serialize)]
    struct Entry<'a> {
        #[serde(flatten)]
        sequenced: &'a Sequenced,
        events: &'a [Event],
    }
    let mut bytes = serde_json::to_vec(&Entry { sequenced, events }).expect("an entry encodes");
    if let Some(seal) = seal {
        bytes.pop();
        bytes.extend_from_slice(b",\"seal\":");
        bytes.extend_from_slice(seal);
        bytes.push(b'}');
    }
    let mut digest = EntryDigest::new(chunked);
    digest.absorb(&bytes);
    digest.finalize().0
}

/// A copy of `engine` through its encoding, its derived indexes rebuilt.
pub fn copy(engine: &Engine) -> Engine {
    let mut copied: Engine = serde_json::from_slice(&serde_json::to_vec(engine).expect("an engine encodes"))
        .expect("an engine decodes from its encoding");
    copied.rebuild_resting();
    copied.restore_indexes();
    copied
}

/// Applies `cmd` at `ts` to `engine` whole, and to a copy of it unit by unit, each unit from the continuation's
/// encoding, with `rebuild` on an engine whose transient fields were dropped and rebuilt, checking the events, root
/// and entry digest agree. Returns the events and the units, `engine` left with the command applied.
pub fn apply_both_ways(engine: &mut Engine, ts: Millis, cmd: Command, rebuild: bool) -> (Vec<Event>, Stepped) {
    let sequenced = Sequenced { seq: engine.last_seq().map_or(0, |seq| seq + 1), ts, cmd };
    let mut stepped = copy(engine);
    let events = engine.apply(&sequenced).expect("in sequence");
    let units = step_through(&mut stepped, &sequenced, None, true, rebuild);
    assert_eq!(units.events, events, "seq {}", sequenced.seq);
    assert_eq!(stepped.state_root(), engine.state_root(), "seq {}", sequenced.seq);
    assert_eq!(units.digest, entry_digest(&sequenced, &events, None, true), "seq {}", sequenced.seq);
    (events, units)
}

/// The continuation of `input`'s command on `engine` once its next unit is the first of `phase`, `engine` there.
pub fn at_phase(engine: &mut Engine, input: &CommandInput, phase: Phase) -> Continuation {
    let sequenced = input.sequenced();
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), true);
    while continuation.frames()[0].phase != phase {
        continuation = engine.step(continuation, input).expect("an honest unit").0;
    }
    continuation
}

/// `continuation` with its locals' `local` set to `walk`.
pub fn with_walk(continuation: &Continuation, local: &str, walk: &serde_json::Value) -> Continuation {
    let mut value: serde_json::Value = serde_json::from_slice(&continuation.encode()).expect("it encodes as JSON");
    value["program"]["locals"][local] = walk.clone();
    Continuation::decode(&serde_json::to_vec(&value).expect("JSON encodes")).expect("it decodes")
}
