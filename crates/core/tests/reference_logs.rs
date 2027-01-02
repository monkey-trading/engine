//! Reference logs: every committed log in `tests/reference/` replays through `Engine::apply` to the
//! state root it recorded after each command. One log is committed per protocol version and never
//! regenerated, so a change that alters any root fails here, naming the first diverging seq. The
//! replay checks the close-out index against a full assessment at every check site. Each log also
//! replays unit by unit (`Engine::step`), to the same roots, events and entry digests, and the latest also unit by unit
//! on a live engine and, from `V120`, counted in place by `apply`, to the whole replay's events, roots, fill times,
//! derived output and derived indexes. The unit-by-unit replay also checks each command's unit count against the bound
//! from which the live path decides whether to count a command (`Engine::trace_bound`). The bound is taken at the
//! command's own input size, and a command whose units exceed it fails the test.

mod common;

use std::any::Any;
use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};

use common::micro::{entry_digest, step_through};
use common::reference::{ReferenceEntry, root_hex};
use common::{BTC, Harness, acct};
use engine_core::command::Command;
use engine_core::machine::{Horizon, TAIL_UNITS_PER_FILLED_ACCOUNT};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;
use engine_core::{CloseoutCoverage, CloseoutOracle, Engine, Fixed};

#[test]
fn every_reference_log_replays_to_its_committed_roots() {
    let logs = reference_logs();
    assert!(!logs.is_empty(), "no reference logs in {}", reference_dir().display());
    let failures: Vec<String> = logs
        .iter()
        .filter_map(|path| verify_roots(&read(path)).err().map(|e| format!("{}: {e}", name(path))))
        .collect();
    assert!(failures.is_empty(), "reference logs no longer replay to their committed roots:\n{}", failures.join("\n"));
}

/// Every reference log replays unit by unit, each unit resumed from the continuation's encoding on an engine whose
/// every transient field was dropped and rebuilt, to the roots, events and entry digests the whole replay gives:
/// the continuation and the state the root commits are all a unit reads. Odd seqs hash their entries in chunks.
#[test]
fn every_reference_log_replays_unit_by_unit() {
    let logs = reference_logs();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failures = std::sync::Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some(path) = logs.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    if let Err(e) = verify_units(&read(path)) {
                        failures.lock().unwrap().push(format!("{}: {e}", name(path)));
                    }
                }
            });
        }
    });
    let failures = failures.into_inner().unwrap();
    assert!(failures.is_empty(), "reference logs diverge unit by unit:\n{}", failures.join("\n"));
}

/// `apply`'s in-place count runs a command's units on the engine itself, its transient fields kept between units and
/// commands, as a step on a live engine does. The latest reference log, run so at every version and, from `V120`,
/// through `apply` under a horizon whose floor no bound reaches, gives each command's events, root, fill times,
/// derived output and derived indexes as the whole replay does, and from `V120` the copy's count.
#[test]
fn the_latest_reference_log_run_unit_by_unit_on_a_live_engine_replays_as_the_whole_log_does() {
    let latest = reference_logs().into_iter().filter_map(|path| Some((version_of(&path)?, path))).max();
    let (_, latest) = latest.expect("a reference log");
    let (mut whole, mut live, mut in_place) = (Engine::new(), Engine::new(), Engine::new());
    let mut counted = 0;
    for entry in read(&latest) {
        let seq = entry.sequenced.seq;
        let events = whole.apply(&entry.sequenced).unwrap_or_else(|e| panic!("seq {seq} refused: {e}"));
        let derived = whole.take_derived();
        let stepped = step_through(&mut live, &entry.sequenced, None, false, false);
        assert_eq!(stepped.events, events, "seq {seq}: a live engine's units");
        let guarded = in_place.protocol_version() >= ProtocolVersion::V120;
        let room = in_place.accounts().len() as u64 * TAIL_UNITS_PER_FILLED_ACCOUNT;
        if guarded {
            // A horizon a sixteenth of which the command's bound reaches, and whose floor, every account's room
            // taken, it does not.
            let bound = in_place.trace_bound(&entry.sequenced);
            let horizon = Horizon { units: 4 * bound + room + 16, reserve: 16 };
            in_place.set_horizon(horizon);
            assert!(bound >= horizon.near() && bound < horizon.guard_at() - room, "seq {seq}: bound {bound}");
        }
        let units = guarded.then(|| in_place.count_units(&entry.sequenced));
        assert_eq!(in_place.apply(&entry.sequenced).expect("in sequence"), events, "seq {seq}: counted in place");
        assert_eq!(in_place.trace_units(), units, "seq {seq}: counted in place to the copy's units");
        for (engine, path) in [(&mut live, "a live engine's units"), (&mut in_place, "counted in place")] {
            assert_eq!(root_hex(engine.state_root()), entry.root, "seq {seq}: {path}");
            assert_eq!(engine.fill_times(), whole.fill_times(), "seq {seq}: {path}");
            assert_eq!(engine.take_derived(), derived, "seq {seq}: {path}");
            assert!(engine.indexes_match_restore() && engine.trails_match_rebuild(), "seq {seq}: {path}'s indexes");
        }
        counted += usize::from(guarded);
    }
    assert!(counted > 0, "{} runs no command under V120", name(&latest));
}

/// The logs reach every part of the close-out index the oracle counts, so the replay's check of it
/// cannot pass vacuously: all but a weekend gap's skip, which `invariants/closeout_index.rs` reaches.
#[test]
fn the_reference_logs_reach_every_part_of_the_close_out_index() {
    let mut total = CloseoutCoverage::default();
    for path in reference_logs() {
        let mut engine = Engine::new();
        engine.set_closeout_oracle(CloseoutOracle { verify: true, ..CloseoutOracle::default() });
        for entry in read(&path) {
            engine.apply(&entry.sequenced).expect("every reference log replays");
        }
        let seen = engine.closeout_coverage();
        total.builds += seen.builds;
        total.price_crossings += seen.price_crossings;
        total.fx_crossings += seen.fx_crossings;
        total.headroom_moves += seen.headroom_moves;
        total.relevels += seen.relevels;
        total.rebands += seen.rebands;
        total.keys += seen.keys;
        total.weekend_skips += seen.weekend_skips;
        total.skipped_calls += seen.skipped_calls;
        total.below_untradeable += seen.below_untradeable;
    }
    let CloseoutCoverage {
        builds,
        price_crossings,
        fx_crossings,
        headroom_moves,
        relevels,
        rebands,
        keys,
        skipped_calls,
        below_untradeable,
        ..
    } = total;
    for (part, count) in [
        ("builds", builds),
        ("price crossings", price_crossings),
        ("FX crossings", fx_crossings),
        ("headroom moves", headroom_moves),
        ("level moves", relevels),
        ("listing moves", rebands),
        ("keys", keys),
        ("skipped calls", skipped_calls),
        ("below accounts with nothing to close", below_untradeable),
    ] {
        assert!(count > 0, "no {part}: {total:?}");
    }
}

#[test]
fn a_changed_root_is_reported_at_its_seq() {
    let mut entries = fresh_log();
    entries[6].root = root_hex([0; 32]);
    let err = verify_roots(&entries).unwrap_err();
    assert!(err.starts_with("root diverges at seq 6:"), "{err}");
}

#[test]
fn a_changed_command_is_reported_at_the_first_seq_it_alters() {
    let mut entries = fresh_log();
    // One extra unit of the smallest decimal on the first deposit changes every root from there on.
    let seq = entries.iter().position(|e| matches!(e.sequenced.cmd, Command::Deposit { .. })).expect("a deposit");
    let Command::Deposit { amount, .. } = &mut entries[seq].sequenced.cmd else { unreachable!("found above") };
    *amount += Fixed::from_raw(1);
    let err = verify_roots(&entries).unwrap_err();
    assert!(err.starts_with(&format!("root diverges at seq {seq}:")), "{err}");
}

#[test]
fn an_out_of_range_stamp_is_refused_at_its_seq() {
    // The stamp this refuses used to panic the engine when it scheduled the first rollover; the
    // refusal names the seq instead, and only a corrupt log carries one. Seq 1, not 0, so the
    // named seq is the one refused.
    let mut entries = fresh_log();
    entries[1].sequenced.ts = i64::MAX;
    let err = verify_roots(&entries).unwrap_err();
    assert!(err.starts_with("seq 1 refused: stamp "), "{err}");
}

#[test]
fn a_refused_sequence_is_reported_at_its_seq() {
    let mut entries = fresh_log();
    // Dropping seq 3 leaves a gap: the engine expects 3 and is handed 4.
    entries.remove(3);
    let err = verify_roots(&entries).unwrap_err();
    assert!(err.starts_with("seq 4 refused: expected seq 3, got 4"), "{err}");
}

#[test]
fn an_empty_log_does_not_verify() {
    assert_eq!(verify_roots(&[]), Err("empty log".to_owned()));
}

#[test]
fn only_jsonl_logs_may_sit_in_the_reference_directory() {
    assert_eq!(logs_among(&["v2.jsonl", ".DS_Store", "v1.jsonl"]), Ok(vec!["v1.jsonl", "v2.jsonl"]));
    assert_eq!(logs_among(&["v1.jsonl", "v2.json"]), Err("v2.json"));
}

// ── Helpers ──

/// Replays `entries` on a fresh engine, comparing the state root after every command.
/// Error cases:
/// - no entries
/// - the engine refuses a command's seq or timestamp, or panics applying it
/// - a root differs from the committed one; the message names the first such seq
fn verify_roots(entries: &[ReferenceEntry]) -> Result<(), String> {
    if entries.is_empty() {
        return Err("empty log".into());
    }
    let mut engine = Engine::new();
    engine.set_closeout_oracle(CloseoutOracle { verify: true, ..CloseoutOracle::default() });
    entries.iter().try_for_each(|entry| {
        let seq = entry.sequenced.seq;
        // A panic is caught so the failure still names the log and the seq.
        panic::catch_unwind(AssertUnwindSafe(|| engine.apply(&entry.sequenced)))
            .map_err(|payload| format!("seq {seq} panicked: {}", panic_message(payload.as_ref())))?
            .map_err(|e| format!("seq {seq} refused: {e}"))?;
        let replayed = root_hex(engine.state_root());
        if replayed != entry.root {
            return Err(format!("root diverges at seq {seq}: committed {}, replay gives {replayed}", entry.root));
        }
        Ok(())
    })
}

/// Replays `entries` whole and unit by unit on fresh engines, comparing each command's events, root and entry digest,
/// and holding each command's units to the bound the live path decides from (`Engine::trace_bound`), at the command's
/// own input, so the bound's part from the state is held to the count.
/// Error cases:
/// - a command's units release other events than the whole replay, reach another root, or halt at another digest
/// - a command takes more units than its bound
fn verify_units(entries: &[ReferenceEntry]) -> Result<(), String> {
    let (mut whole, mut stepped) = (Engine::new(), Engine::new());
    entries.iter().try_for_each(|entry| {
        let seq = entry.sequenced.seq;
        let events = whole.apply(&entry.sequenced).map_err(|e| format!("seq {seq} refused: {e}"))?;
        let chunked = seq % 2 == 1;
        let bound = stepped.trace_bound_at_own_size(&entry.sequenced);
        let units =
            panic::catch_unwind(AssertUnwindSafe(|| step_through(&mut stepped, &entry.sequenced, None, chunked, true)))
                .map_err(|payload| format!("seq {seq} panicked unit by unit: {}", panic_message(payload.as_ref())))?;
        if units.units > bound {
            return Err(format!(
                "seq {seq}: {} units, past the bound of {bound} the live path counts from",
                units.units
            ));
        }
        if units.events != events {
            return Err(format!("seq {seq}: units release {:?}, the whole replay {events:?}", units.events));
        }
        let root = root_hex(stepped.state_root());
        if root != entry.root {
            return Err(format!("seq {seq}: units reach {root}, committed {}", entry.root));
        }
        if units.digest != entry_digest(&entry.sequenced, &events, None, chunked) {
            return Err(format!("seq {seq}: HALT's digest is not the entry's"));
        }
        Ok(())
    })
}

/// The directory holding one reference log per protocol version.
fn reference_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/reference")
}

/// Every log in the reference directory, in name order; panics on a file `logs_among` refuses.
fn reference_logs() -> Vec<PathBuf> {
    let dir = reference_dir();
    let names: Vec<String> = fs::read_dir(&dir)
        .expect("reference directory is readable")
        .map(|entry| entry.expect("directory entry is readable").file_name().to_string_lossy().into_owned())
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let logs =
        logs_among(&names).unwrap_or_else(|stray| panic!("{stray} in {} is not a .jsonl reference log", dir.display()));
    logs.into_iter().map(|log| dir.join(log)).collect()
}

/// The `.jsonl` logs among a directory's file names, in name order, skipping hidden files such as
/// `.DS_Store`.
/// Error cases:
/// - any other file, returned so a misnamed log cannot go unreplayed
fn logs_among<'a>(names: &[&'a str]) -> Result<Vec<&'a str>, &'a str> {
    let mut logs: Vec<&str> = names.iter().copied().filter(|name| !name.starts_with('.')).collect();
    if let Some(stray) = logs.iter().find(|name| !name.ends_with(".jsonl")) {
        return Err(stray);
    }
    logs.sort();
    Ok(logs)
}

/// A short log with the roots this build produces, so the verifier's own tests hold whatever the
/// committed logs say.
fn fresh_log() -> Vec<ReferenceEntry> {
    let mut h = Harness::new();
    h.deposit(acct(1), "1000");
    h.price(BTC, "100000");
    h.market_order(acct(1), BTC, Side::Buy, "0.001", "100000");
    let mut engine = Engine::new();
    h.log
        .into_iter()
        .map(|sequenced| {
            engine.apply(&sequenced).expect("the harness sequenced it");
            ReferenceEntry { root: root_hex(engine.state_root()), sequenced }
        })
        .collect()
}

/// The message a panic carried, when it is a string.
fn panic_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("")
}

/// The protocol version a reference log's name gives, `v<N>.jsonl`; none for a log of another name, such as a
/// carried genesis's.
fn version_of(path: &Path) -> Option<u32> {
    name(path).strip_prefix('v')?.strip_suffix(".jsonl")?.parse().ok()
}

/// The log's file name, which names its protocol version.
fn name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// Parses a reference log; panics naming the file and line of the first entry that does not parse.
fn read(path: &Path) -> Vec<ReferenceEntry> {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.lines()
        .enumerate()
        .map(|(n, line)| {
            serde_json::from_str(line).unwrap_or_else(|e| panic!("{} line {}: {e}", path.display(), n + 1))
        })
        .collect()
}
