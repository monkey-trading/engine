//! The authority on what a step's witness needs (`engine_core::witness::classes`): every read each command of every
//! reference log makes, unit by unit, is of a mode the classes of the kind of leaf it reads allow. The mass events run
//! the same check in `mass_events_benchmark`.

mod common;

use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::reads::{apply_classified, unclassed};
use common::reference::ReferenceEntry;
use engine_core::Engine;
use engine_core::machine::{Read, ReadMode};

#[test]
fn every_read_of_every_reference_log_is_one_its_kind_allows() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/reference");
    let mut logs: Vec<_> =
        fs::read_dir(&dir).expect("the reference logs").map(|e| e.expect("an entry").path()).collect();
    logs.sort();
    let next = AtomicUsize::new(0);
    let failures = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some(path) = logs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let text = fs::read_to_string(path).expect("a reference log");
                    let mut engine = Engine::new();
                    for line in text.lines() {
                        let entry: ReferenceEntry = serde_json::from_str(line).expect("an entry");
                        let (_, unclassed) = apply_classified(&mut engine, &entry.sequenced);
                        let name = path.file_name().expect("a name").to_string_lossy().into_owned();
                        failures.lock().unwrap().extend(unclassed.into_iter().map(|why| format!("{name} {why}")));
                    }
                }
            });
        }
    });
    let failures = failures.into_inner().unwrap();
    assert!(failures.is_empty(), "reads no class allows:\n{}", failures.join("\n"));
}

#[test]
fn a_read_its_kinds_classes_do_not_allow_is_named() {
    let read = |collection, mode| Read { collection, mode, key: None, entries: 1 };
    assert_eq!(unclassed(&read("period_results", ReadMode::First)), None);
    assert!(unclassed(&read("withdrawal_approvals", ReadMode::Iteration)).is_some_and(|why| why.contains("Iteration")));
    assert!(unclassed(&read("no_such_set", ReadMode::Key)).is_some_and(|why| why.contains("no kind")));
}
