//! The check that every read a command's units make is of a mode the classes of the kind of leaf it reads allow
//! (`engine_core::witness::classes`), the authority on what a step's witness needs.

use engine_core::Engine;
use engine_core::command::Sequenced;
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation, Read};
use engine_core::witness::collection_kind;

use super::witness::{self, Proved};

/// Why a read is not one its kind's classes allow, or `None` when it is.
pub fn unclassed(read: &Read) -> Option<String> {
    match collection_kind(read.collection) {
        None => Some(format!("{} has no kind of leaf", read.collection)),
        Some(kind) if !kind.modes().contains(&read.mode) => Some(format!(
            "{} read by {:?}, which {kind}'s classes {:?} do not allow",
            read.collection,
            read.mode,
            kind.classes()
        )),
        Some(_) => None,
    }
}

/// Applies `sequenced` to `engine` unit by unit, checking each read, and returns its events with every read no class
/// allows, each named with the command's seq and the unit's phase.
pub fn apply_classified(engine: &mut Engine, sequenced: &Sequenced) -> (Vec<Event>, Vec<String>) {
    let input = CommandInput::new(sequenced.clone(), None);
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), false);
    let (mut events, mut unclassed_reads) = (Vec::new(), Vec::new());
    while continuation.halted().is_none() {
        let report;
        (continuation, report) =
            engine.step(continuation, &input).unwrap_or_else(|e| panic!("seq {}: {e}", sequenced.seq));
        for read in &report.reads.reads {
            if let Some(why) = unclassed(read) {
                unclassed_reads.push(format!("seq {} {:?}: {why}", sequenced.seq, report.phase));
            }
        }
        events.extend(report.events);
    }
    (events, unclassed_reads)
}

thread_local! {
    /// While on, the units `Harness::cmd` and `Book::apply` ran, each also from its witness.
    static PROVING: std::cell::Cell<Option<Proved>> = const { std::cell::Cell::new(None) };
    /// Whether a case's measure is timing the commands applied now (`measured`).
    static MEASURED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// While on, the reads no class allows that `Harness::cmd` and `Book::apply` met on this thread, which then run
    /// each command unit by unit.
    static CLASSIFYING: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// From now on this thread, runs each command `Harness::cmd` and `Book::apply` apply unit by unit, keeping the reads
/// no class allows.
pub fn classify_reads() {
    CLASSIFYING.set(Some(Vec::new()));
}

/// The reads no class allows kept since `classify_reads`, ending the check.
pub fn unclassed_reads() -> Vec<String> {
    CLASSIFYING.take().unwrap_or_default()
}

/// From now on this thread, runs each command `Harness::cmd` and `Book::apply` apply within `measured` unit by unit,
/// each unit also from its witness (`witness::prove_command`).
pub fn prove_units() {
    witness::quiet_missing();
    PROVING.set(Some(Proved::default()));
}

/// The units run since `prove_units`, ending the proofs.
pub fn proved_units() -> Proved {
    PROVING.take().unwrap_or_default()
}

/// Whether units are being proved, since `prove_units`.
pub fn proving() -> bool {
    let proved = PROVING.take();
    let on = proved.is_some();
    PROVING.set(proved);
    on
}

/// Runs `work`, the part of a case its measure times, whose commands `prove_units` proves.
pub fn measured<T>(work: impl FnOnce() -> T) -> T {
    let outer = MEASURED.replace(true);
    let out = work();
    MEASURED.set(outer);
    out
}

/// `engine.apply(sequenced)`, or while reads are being classified its units, keeping the reads no class allows, or
/// while units are being proved and a case's measure times it its units, each also from its witness.
pub fn apply(engine: &mut Engine, sequenced: &Sequenced) -> Vec<Event> {
    if MEASURED.get()
        && let Some(mut proved) = PROVING.take()
    {
        let mut lead = witness::copy(engine);
        let events = witness::prove_command(&mut lead, engine, sequenced, false, &mut proved, &mut |_| {});
        PROVING.set(Some(proved));
        return events;
    }
    if CLASSIFYING.with_borrow(Option::is_none) {
        return engine.apply(sequenced).expect("in sequence");
    }
    let (events, unclassed) = apply_classified(engine, sequenced);
    CLASSIFYING.with_borrow_mut(|kept| kept.as_mut().expect("classifying").extend(unclassed));
    events
}
