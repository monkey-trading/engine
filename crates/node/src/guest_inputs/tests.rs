use std::collections::BTreeSet;

use engine_core::protocol::ProtocolVersion;

use super::*;
use crate::test_support::scratch_dir;

#[test]
fn each_kind_of_the_latest_reference_log_writes_an_input_whose_native_statement_is_the_guests() {
    let dir = made(scratch_dir("guest-inputs-each-kind"));
    let written = write(&latest_reference_log(), &dir, Selection::EachKind, Address::ZERO).expect("the inputs");
    let kinds: BTreeSet<&str> = written.iter().map(|step| step.kind.as_str()).collect();
    assert_eq!(kinds.len(), written.len(), "one input a kind: {kinds:?}");
    for kind in ["input", "dispatch", "prices", "finish"] {
        assert!(kinds.contains(kind), "no {kind} input: {kinds:?}");
    }
    for step in &written {
        let name = step.name();
        let bytes = fs::read(dir.join(&name)).expect("the input");
        let statement = fs::read(dir.join(format!("{name}.statement"))).expect("its statement");
        let ran = engine_core::guest::run(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(ran.encode(), statement, "{name}");
        assert_eq!((ran.binding.step, ran.binding.game), (step.unit, Address::ZERO), "{name}");
    }
}

#[test]
fn named_micro_steps_are_written_and_one_the_log_does_not_hold_is_refused() {
    let log = latest_reference_log();
    let first = write(&log, &made(scratch_dir("guest-inputs-first")), Selection::EachKind, Address::ZERO).unwrap();
    let dispatch = first.iter().find(|step| step.kind == "dispatch").expect("a dispatch");
    let named = made(scratch_dir("guest-inputs-named"));
    let game = Address::repeat_byte(7);
    let picked = Selection::At(BTreeSet::from([(dispatch.seq, dispatch.unit)]));
    let written = write(&log, &named, picked, game).expect("the named input");
    assert_eq!(written.iter().map(StepInput::name).collect::<Vec<_>>(), vec![dispatch.name()]);
    let ran = engine_core::guest::run(&fs::read(named.join(dispatch.name())).expect("read")).expect("runs");
    assert_eq!(ran.binding.game, game);
    let missing = Selection::At(BTreeSet::from([(u64::MAX, 0)]));
    let refused = write(&log, &made(scratch_dir("guest-inputs-missing")), missing, game);
    assert!(refused.is_err_and(|e| e.to_string().contains("no micro-step")));
}

#[test]
fn a_micro_step_parses_as_seq_and_unit() {
    assert_eq!("12:3".parse::<At>().expect("parses"), At { seq: 12, unit: 3 });
    assert!("12".parse::<At>().is_err());
    assert!("12:x".parse::<At>().is_err());
}

// ── Helpers ──

fn latest_reference_log() -> PathBuf {
    let name = format!("{:?}.jsonl", ProtocolVersion::LATEST).to_lowercase();
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/reference").join(name)
}

/// `dir`, created.
fn made(dir: PathBuf) -> PathBuf {
    fs::create_dir_all(&dir).expect("creates");
    dir
}
