//! The check that every read a command's units make is of a mode the classes of the kind of leaf it reads allow
//! (`engine_core::witness::classes`), the authority on what a step's witness needs.

use engine_core::Engine;
use engine_core::command::Sequenced;
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation, Read};
use engine_core::witness::collection_kind;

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

/// `engine.apply(sequenced)`, or while reads are being classified its units, keeping the reads no class allows.
pub fn apply(engine: &mut Engine, sequenced: &Sequenced) -> Vec<Event> {
    if CLASSIFYING.with_borrow(Option::is_none) {
        return engine.apply(sequenced).expect("in sequence");
    }
    let (events, unclassed) = apply_classified(engine, sequenced);
    CLASSIFYING.with_borrow_mut(|kept| kept.as_mut().expect("classifying").extend(unclassed));
    events
}
