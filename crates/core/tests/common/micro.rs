//! Running a command as micro-steps: from INIT to HALT, each unit resumed from the continuation's encoding, and the
//! entry digest the log's command prefix takes, computed whole.

use engine_core::Engine;
use engine_core::command::Sequenced;
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation, EntryDigest, Phase};
use serde::Serialize;

/// What a command did, run unit by unit.
pub struct Stepped {
    /// The events the units released, in order.
    pub events: Vec<Event>,
    /// HALT's d.
    pub digest: [u8; 32],
    /// The units from INIT to HALT.
    pub units: u64,
    /// The most entries any one unit read.
    pub largest_read: u64,
    /// The longest continuation encoding between two units, in bytes.
    pub largest_continuation: usize,
    /// The phase of each unit but a drain unit, in order.
    pub phases: Vec<Phase>,
    /// The units that only put pending event bytes into the digest.
    pub drains: u64,
    /// Each unit's phase, as its report names it, and whether it only drained, in order.
    pub trace: Vec<(Phase, bool)>,
    /// For the unit that returned to a horizon restore point, its place in the trace and the events kept from before
    /// the point.
    pub restored: Option<(usize, u64)>,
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
        largest_continuation: 0,
        phases: vec![],
        drains: 0,
        trace: vec![],
        restored: None,
    };
    while continuation.halted().is_none() {
        let encoded = continuation.encode();
        stepped.largest_continuation = stepped.largest_continuation.max(encoded.len());
        continuation = Continuation::decode(&encoded).expect("a continuation decodes from its encoding");
        if rebuild {
            engine.rebuild_transients();
        }
        let report;
        (continuation, report) =
            engine.step(continuation, &input).unwrap_or_else(|e| panic!("seq {}: {e}", sequenced.seq));
        stepped.largest_read = stepped.largest_read.max(report.reads.entries());
        if let Some(kept) = report.restored {
            // The events released after the restore point are undone.
            stepped.events.truncate(kept as usize);
            stepped.restored = Some((stepped.trace.len(), kept));
        }
        stepped.trace.push((report.phase, report.drain));
        if report.drain {
            stepped.drains += 1;
        } else {
            stepped.phases.push(report.phase);
        }
        stepped.events.extend(report.events);
    }
    stepped.units = continuation.units();
    stepped.digest = continuation.halted().expect("halted").0;
    stepped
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
