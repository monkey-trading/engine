use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use engine_core::carry::CarryPart;
use engine_core::command::{Command, Sequenced};
use engine_core::emissions::EmissionSchedule;
use engine_core::staking::StakingCheckpoint;
use engine_core::types::AccountId;

use super::*;
use crate::log::{CommandEntry, LogEntry};
use crate::sequencer::fixture_tests::signed_fixture;
use crate::test_support::scratch_dir;

/// The node's reference log whose genesis carries the reference session's state, at its last checkpoint a source
/// that can be carried again.
const CARRIED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/reference/v90-carried.jsonl");
/// The node's reference log of the session through `V90`'s activation, frozen as a carry's source at its end.
const SESSION: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/reference/v90.jsonl");

/// `entries`, one JSON line each, in a single log file under a scratch directory for `label`.
fn write_entries(label: &str, entries: &[LogEntry]) -> PathBuf {
    let dir = scratch_dir(label);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("log.jsonl");
    let mut file = fs::File::create(&path).unwrap();
    for entry in entries {
        writeln!(file, "{}", serde_json::to_string(entry).unwrap()).unwrap();
    }
    path
}

/// The engine `parts` leave after a fresh node's genesis staking, as a start's pre-run runs them.
pub(super) fn pre_run(parts: &[CarryPart]) -> engine_core::Engine {
    pre_run_at(parts, 0).unwrap()
}

/// `pre_run`, stamped at `ts`, with staking from a day in.
fn pre_run_at(parts: &[CarryPart], ts: engine_core::types::Millis) -> anyhow::Result<engine_core::Engine> {
    let cfg = staking_from_a_day_in();
    let cmds = crate::sequencer::carried_genesis_commands(&cfg.genesis, parts);
    let (auth, operator) = (cfg.client_auth().unwrap(), cfg.operator().unwrap());
    crate::sequencer::genesis::check_carried_genesis_at(&auth, operator, cmds, ts)
}

/// The dev config, its genesis initialising staking from a day in.
fn staking_from_a_day_in() -> crate::config::NodeConfig {
    let mut cfg = crate::test_support::dev_config();
    cfg.genesis.staking = Some(engine_core::staking::StakingConfig {
        liquidity_floor: engine_core::Fixed::from_int(1),
        epoch_ms: 86_400_000,
        start_ms: 86_400_000,
        cooldown_ms: 3 * 86_400_000,
    });
    cfg
}

/// A start carries the source's emission schedule only when it is the minter's, to the millisecond and the base
/// unit, and refuses any other under Critical `carry_refused`.
#[test]
fn a_carried_emission_schedule_must_be_the_minters() {
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let (cfg, file) = (staking_from_a_day_in(), build(Path::new(CARRIED), None).unwrap());
    let carried = pre_run(&file.parts).emissions().expect("the source initialised emissions").schedule;
    boot::check_carried_parts(&cfg, &file, Some(carried), 0).unwrap();
    boot::check_carried_parts(&cfg, &file, None, 0).unwrap();
    assert!(alerts.try_recv().is_err(), "the minter's schedule raises nothing");

    let budget = |units| engine_core::emissions::TokenUnits(units);
    for minter in [
        EmissionSchedule { start_ms: carried.start_ms + 1, ..carried },
        EmissionSchedule { start_ms: carried.start_ms - 1, ..carried },
        EmissionSchedule { period_budget: budget(carried.period_budget.0 + 1), ..carried },
    ] {
        let refused = boot::check_carried_parts(&cfg, &file, Some(minter), 0).unwrap_err();
        assert!(format!("{refused:#}").contains("differs from the minter's"), "{refused:#}");
        let alert = alerts.try_recv().expect("a mismatch raises Critical");
        assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("carry_refused", "ERROR"));
    }
}

#[test]
fn a_start_held_past_its_staking_start_is_refused_by_its_pre_run() {
    let file = build(Path::new(CARRIED), None).unwrap();
    assert!(pre_run_at(&file.parts, 86_400_000).is_ok());
    let error = pre_run_at(&file.parts, 86_400_001).unwrap_err();
    assert!(format!("{error:#}").contains("genesis.staking"), "{error:#}");
}

#[test]
fn a_carry_whose_parts_apply_but_leave_it_unfinished_is_refused_at_the_start() {
    let file = build(Path::new(CARRIED), None).unwrap();
    assert!(boot::check_finished(&pre_run(&file.parts), &file).is_ok());
    let mut cut = file.clone();
    while cut.parts.last().is_some_and(|part| !matches!(part, CarryPart::Begin { .. })) {
        cut.parts.pop();
        let error = pre_run_at(&cut.parts, 0).unwrap_err();
        assert!(format!("{error:#}").contains("do not finish"), "{} parts: {error:#}", cut.parts.len());
    }
    // A file whose parts do not end the carry does not read.
    let out = scratch_dir("carry-file-unended").join("carry.json");
    fs::create_dir_all(out.parent().unwrap()).unwrap();
    let mut unended = file;
    unended.parts.pop();
    fs::write(&out, serde_json::to_vec(&unended).unwrap()).unwrap();
    assert!(format!("{:#}", read(&out).unwrap_err()).contains("do not end the carry"));
}

/// Checks that `file`'s parts apply in full after a fresh node's genesis staking, as a start's pre-run does.
fn apply_after_genesis(file: &CarryFile) {
    let mut cfg = crate::test_support::dev_config();
    cfg.genesis.staking = Some(engine_core::staking::StakingConfig {
        liquidity_floor: engine_core::Fixed::from_int(1),
        epoch_ms: 86_400_000,
        start_ms: 0,
        cooldown_ms: 3 * 86_400_000,
    });
    let cmds = crate::sequencer::carried_genesis_commands(&cfg.genesis, &file.parts);
    let engine =
        crate::sequencer::genesis::check_genesis_commands(&cfg.client_auth().unwrap(), cfg.operator().unwrap(), cmds)
            .unwrap();
    assert_eq!(engine.carried_from(), Some(file.source));
}

#[test]
fn a_carry_file_builds_from_a_source_logs_last_checkpoint_and_reads_back() {
    let file = build(Path::new(CARRIED), None).unwrap();
    assert!(matches!(file.parts.first(), Some(CarryPart::Begin { source, .. }) if *source == file.source));
    assert_eq!(file.parts.last(), Some(&CarryPart::End));
    assert!(file.totals.accounts > 0 && file.totals.awards > 0, "{:?}", file.totals);
    let out = scratch_dir("carry-file-round-trip").join("carry.json");
    fs::create_dir_all(out.parent().unwrap()).unwrap();
    let written = write(&file, &out).unwrap();
    let (read_back, sha256) = read(&out).unwrap();
    assert_eq!((read_back, sha256), (file.clone(), written));
    assert!(write(&file, &out).is_err(), "an existing file is never overwritten");
    // The same checkpoint named by its seq gives the same file.
    assert_eq!(build(Path::new(CARRIED), Some(file.source.seq)).unwrap(), file);
}

#[test]
fn a_source_whose_carry_would_lose_state_or_has_no_checkpoint_there_is_refused() {
    // A checkpoint of the session from before it froze has rotation on and its mirror short of its blocks.
    let mut checkpoints = Vec::new();
    crate::log::read_file(Path::new(SESSION), |entry| {
        if let LogEntry::Checkpoint(checkpoint) = entry {
            checkpoints.push(checkpoint.seq);
        }
        Ok(())
    })
    .unwrap();
    let before_the_freeze = checkpoints[checkpoints.len() - 3];
    let error = build(Path::new(SESSION), Some(before_the_freeze)).unwrap_err();
    assert!(format!("{error:#}").contains("cannot be carried"), "{error:#}");
    let not_a_checkpoint = build(Path::new(CARRIED), Some(1)).unwrap_err();
    assert!(format!("{not_a_checkpoint:#}").contains("holds no checkpoint at seq 1"), "{not_a_checkpoint:#}");
}

#[test]
fn a_file_whose_source_is_not_its_first_parts_is_refused() {
    let mut file = build(Path::new(CARRIED), None).unwrap();
    file.source.seq += 1;
    let out = scratch_dir("carry-file-mismatched").join("carry.json");
    fs::create_dir_all(out.parent().unwrap()).unwrap();
    fs::write(&out, serde_json::to_vec(&file).unwrap()).unwrap();
    assert!(format!("{:#}", read(&out).unwrap_err()).contains("do not begin with its source"));
}

/// The host controls the disk, so totals edited past what the parts carry are refused, not logged as carried.
#[test]
fn a_file_whose_totals_are_not_what_its_parts_carry_is_refused() {
    let file = build(Path::new(CARRIED), None).unwrap();
    let dir = scratch_dir("carry-file-totals");
    fs::create_dir_all(&dir).unwrap();
    let edits: [fn(&mut StateCarried); 4] = [
        |totals| totals.accounts += 1,
        |totals| totals.entitled.0 += 1,
        |totals| totals.staked.0 += 1,
        |totals| totals.awards += 1,
    ];
    for (index, edit) in edits.into_iter().enumerate() {
        let mut edited = file.clone();
        edit(&mut edited.totals);
        let out = dir.join(format!("carry-{index}.json"));
        fs::write(&out, serde_json::to_vec(&edited).unwrap()).unwrap();
        let refused = read(&out).unwrap_err();
        assert!(format!("{refused:#}").contains("not what its parts carry"), "{index}: {refused:#}");
    }
}

/// `engine replay` refuses a log whose replay ended with its carry in progress, and, with `--carry-source`, one whose
/// replay carried from nowhere, as when the engine refused a part, though its parts tie to the signed source.
#[test]
fn the_replay_refuses_an_unfinished_carry_and_one_its_engine_refused() {
    let source = write_entries("carry-replayed-source", &signed_fixture(Path::new(CARRIED)));
    let file = build(&source, None).unwrap();
    let (stakes, through) = source_stakes(&source, &file);
    let carried = write_entries("carry-replayed-carried", &carried_log(&file, &stakes, through));
    assert!(check_replayed(&pre_run(&file.parts), &carried, Some(&source)).is_ok());
    let nothing = engine_core::Engine::new();
    assert!(check_replayed(&nothing, &carried, None).is_ok());
    let refused = check_replayed(&nothing, &carried, Some(&source)).unwrap_err();
    assert!(format!("{refused:#}").contains("a part was refused"), "{refused:#}");
    let mut parts = file.parts;
    parts.pop();
    let mut cfg = crate::test_support::dev_config();
    cfg.genesis.staking = Some(engine_core::staking::StakingConfig {
        liquidity_floor: engine_core::Fixed::from_int(1),
        epoch_ms: 86_400_000,
        start_ms: 86_400_000,
        cooldown_ms: 3 * 86_400_000,
    });
    let cmds = crate::sequencer::carried_genesis_commands(&cfg.genesis, &parts);
    let (auth, operator) = (cfg.client_auth().unwrap(), cfg.operator().unwrap());
    let unfinished = crate::sequencer::genesis::check_genesis_commands_at(&auth, operator, cmds, 0).unwrap();
    assert!(unfinished.carry_progress().is_some());
    let refused = check_replayed(&unfinished, &carried, None).unwrap_err();
    assert!(format!("{refused:#}").contains("did not finish"), "{refused:#}");
}

#[test]
fn the_replay_check_ties_a_carried_log_to_its_signed_source() {
    let source = write_entries("carry-replay-source", &signed_fixture(Path::new(CARRIED)));
    let file = build(&source, None).unwrap();
    apply_after_genesis(&file);
    let (stakes, through) = source_stakes(&source, &file);
    let carried = write_entries("carry-replay-carried", &carried_log(&file, &stakes, through));
    let from = check_carried(&carried, &source).unwrap();
    assert_eq!((from.source, from.accounts, from.awards), (file.source, file.totals.accounts, file.totals.awards));
    assert_eq!(from.signer, AccountId(crate::tee::EnclaveKey::test_key().address()));

    // A source whose checkpoint there is signed by no key it names is refused.
    let mut forged = signed_fixture(Path::new(CARRIED));
    for entry in &mut forged {
        if let LogEntry::Checkpoint(checkpoint) = entry
            && checkpoint.seq == file.source.seq
        {
            checkpoint.signer = format!("{}", AccountId([0x5e; 20]));
        }
    }
    let forged = write_entries("carry-replay-forged", &forged);
    assert!(format!("{:#}", check_carried(&carried, &forged).unwrap_err()).contains("checkpoint"));

    // A carried log that left an entitlement out of its genesis carried other values than the source's state.
    let mut short = file.clone();
    for part in &mut short.parts {
        if let CarryPart::Entitlements { entries } = part {
            entries.pop();
        }
    }
    let partial = write_entries("carry-replay-partial", &carried_log(&short, &stakes, through));
    let error = check_carried(&partial, &source).unwrap_err();
    assert!(format!("{error:#}").contains("other values"), "{error:#}");

    // Its stakes mirrored again to the source's total but split otherwise are not the source's; one short of the
    // total never reaches the frontier, so the log ends before they are all mirrored again.
    let mut moved = stakes.clone();
    let (first, second) = (*moved.keys().next().unwrap(), AccountId([0x5f; 20]));
    let amount = moved.remove(&first).unwrap();
    moved.insert(second, amount);
    let split = write_entries("carry-replay-split", &carried_log(&file, &moved, through));
    let error = check_carried(&split, &source).unwrap_err();
    assert!(format!("{error:#}").contains("not the source's"), "{error:#}");
    let mut fewer = stakes.clone();
    fewer.pop_first();
    let short = write_entries("carry-replay-short", &carried_log(&file, &fewer, through));
    let error = check_carried(&short, &source).unwrap_err();
    assert!(format!("{error:#}").contains("before its stakes are mirrored again"), "{error:#}");
}

/// The stakes the source log at `path` holds at `file`'s carried checkpoint, and its completed frontier there.
fn source_stakes(path: &Path, file: &CarryFile) -> (BTreeMap<AccountId, TokenUnits>, StakingCheckpoint) {
    let engine = crate::exit::engine_at_checkpoint(path, file.source.seq).unwrap();
    let through = engine.staking().and_then(|staking| staking.completed_through).expect("a completed scan");
    (engine.staked_balances().clone(), through)
}

/// The log a fresh node writes carrying `file`: its genesis, stamped 0, then `stakes` mirrored again, one stake an
/// account at the source's frontier `through`, and that frontier, as the watcher sequences them, but with no block
/// time, which from `V121` may not be after the stamp of 0.
fn carried_log(
    file: &CarryFile,
    stakes: &BTreeMap<AccountId, TokenUnits>,
    through: StakingCheckpoint,
) -> Vec<LogEntry> {
    let mut cfg = crate::test_support::dev_config();
    cfg.genesis.staking = Some(engine_core::staking::StakingConfig {
        liquidity_floor: engine_core::Fixed::from_int(1),
        epoch_ms: 86_400_000,
        start_ms: 86_400_000,
        cooldown_ms: 3 * 86_400_000,
    });
    let cmds = crate::sequencer::carried_genesis_commands(&cfg.genesis, &file.parts);
    let (auth, operator) = (cfg.client_auth().unwrap(), cfg.operator().unwrap());
    let mut log = crate::sequencer::genesis::sequenced_genesis(&auth, operator, cmds, 0);
    let block = through.block;
    let mirrors = stakes.iter().map(|(&account, &amount)| Command::Stake {
        account,
        amount,
        block,
        chain_ref: format!("0xagain:{account}"),
        input: None,
    });
    let frontier =
        Command::StakingProgress { block, block_hash: through.block_hash, block_time: None, named_turn: None };
    let seq = log.len() as u64;
    log.extend((seq..).zip(mirrors.chain([frontier])).map(|(seq, cmd)| Sequenced { seq, ts: 0, cmd }));
    log.into_iter().map(|sequenced| LogEntry::Command(CommandEntry { sequenced, events: None, seal: None })).collect()
}

#[test]
fn a_carry_past_what_a_start_reads_into_memory_is_refused_both_ways() {
    let file = build(Path::new(CARRIED), None).unwrap();
    let bytes = encode_within(&file, u64::MAX).unwrap();
    let length = bytes.len() as u64;
    assert_eq!(encode_within(&file, length).unwrap(), bytes, "a carry at the bound is built");
    let error = encode_within(&file, length - 1).unwrap_err();
    assert!(format!("{error:#}").contains("a start reads into memory"), "{error:#}");
    let path = scratch_dir("carry-file-oversize").join("carry.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, &bytes).unwrap();
    assert_eq!(read_within(&path, length).unwrap().0, file, "and read");
    let error = read_within(&path, length - 1).unwrap_err();
    assert!(format!("{error:#}").contains("longer than a carry file may be"), "{error:#}");
}

#[test]
fn the_carried_reference_log_carries_the_reference_sessions_last_checkpoint() {
    let source = write_entries("carry-reference-pair", &signed_fixture(Path::new(SESSION)));
    let from = check_carried(Path::new(CARRIED), &source).unwrap();
    assert_eq!(from.signer, AccountId(crate::tee::EnclaveKey::test_key().address()));
}
