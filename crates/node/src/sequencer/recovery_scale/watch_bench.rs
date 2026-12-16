//! The pace of `engine watch`'s replay against launch flow: the watcher's copy of a log of launch flow on #905's
//! launch book, replayed as it is opened by the follower the watcher is built on (`standby::Follower`), in
//! commands a second against the projected 87 a second the launch's flow brings (`ops/runbooks/sev-snp-host.md`).
//! `REPLAY_BENCH_DIR` holds the book's encoding and the log, written on the first run as `replay_bench` writes
//! them and read on each; `RECOVERY_LAUNCH_SECS` (an hour) sets how much flow, and `RECOVERY_ACCOUNTS` the book.

use std::sync::Arc;
use std::time::Instant;

use engine_core::types::AccountId;

use crate::log::ReplayWorkers;
use crate::sequencer::recovery_scale::bench::write;
use crate::sequencer::recovery_scale::flow::SEGMENT_COMMANDS;
use crate::sequencer::recovery_scale::handover::copy_log;
use crate::sequencer::recovery_scale::restart::DOMAIN;
use crate::sequencer::recovery_scale::{Base, cpu_secs, env};
use crate::standby::Follower;
use crate::tee::EnclaveKey;

/// The commands a second the launch's flow is projected to bring.
const LAUNCH_COMMANDS_PER_SECOND: f64 = 87.0;

#[test]
#[ignore = "the watcher's replay pace on the launch book, for the watcher runbook's figures"]
fn watch_replay_keeps_pace_with_launch_flow() {
    let dir = std::path::PathBuf::from(std::env::var("REPLAY_BENCH_DIR").expect("REPLAY_BENCH_DIR"));
    let key = Arc::new(EnclaveKey::test_key());
    let signer = AccountId(key.address());
    if !dir.join("base.json").exists() {
        write(&dir, key);
    }
    let base = Base { encoded: std::fs::read_to_string(dir.join("base.json")).expect("the book's encoding") };
    // The watcher's copy, its completed segments linked, written once.
    let copy = dir.join("watch-copy");
    if !copy.exists() {
        copy_log(&dir.join("log"), &copy).expect("the watcher's copy");
    }
    let cores = std::thread::available_parallelism().expect("the cores this process may use");
    let workers = ReplayWorkers::from(env("RECOVERY_REPLAY_WORKERS", cores));
    let (started, cpu) = (Instant::now(), cpu_secs());
    let follower = Follower::open_seeded(
        (&copy, SEGMENT_COMMANDS, workers),
        (DOMAIN, signer, [signer].into()),
        (None, None, None, None, Vec::new(), None),
        (|| base.engine(), None),
        |_| Ok(()),
    )
    .expect("the replica builds");
    let (took, cpu) = (started.elapsed(), cpu_secs() - cpu);
    let commands = follower.replica().last_seq().expect("a command") + 1;
    let rate = commands as f64 / took.as_secs_f64();
    println!(
        "BENCH watch_replay commands={commands} s={:.1} commands_per_s={rate:.0} launch_commands_per_s={LAUNCH_COMMANDS_PER_SECOND} \
         headroom={:.0}x cpu_s={cpu:.1}",
        took.as_secs_f64(),
        rate / LAUNCH_COMMANDS_PER_SECOND
    );
    assert!(
        rate > LAUNCH_COMMANDS_PER_SECOND,
        "the replay's {rate:.0} commands a second trails launch flow's {LAUNCH_COMMANDS_PER_SECOND}"
    );
}
