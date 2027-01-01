//! Times the replay dispute's moves against launch flow, for the security model's figures. A log of launch flow on the
//! launch book is followed as a side follows its log (`dispute::states::Follower`), storing a state at each checkpoint.
//! Then 16, 4 and 1 games of the newest checkpoint at once compute the first round's claims between commands. Each game
//! is a task of a tokio runtime whose replays and opening run on its blocking pool, as the node runs them. Each then
//! opens a command as a move does: it checks the engine before the command against its root, copies it, and computes
//! the opening's claims on the copy, from the newest state the round stored before it. The games open different
//! commands, or with `DISPUTE_BENCH_SAME_INSTRUCTION` the checkpoint's last. Each game's time to the round's claims, and
//! then to the opening's, is printed, with the states' sizes, the time one state takes to encode and the peak resident
//! memory, sampled every 100 ms while the games run. The peak depends on the allocator, so the security model's figures
//! name the target the bench was built for: the enclave's node is built for musl, the host's and the watcher's for glibc.
//! `DISPUTE_BENCH_GAMES` names the group sizes, as `16,4,1`, and a process of its own can measure each alone. Each group
//! asserts that no more openings hold an engine than the replay limit allows. Each set of games starts with a store
//! that holds the parent checkpoint's state alone, as a trading server's holds it when a challenge arrives.
//!
//! `REPLAY_BENCH_DIR` holds the book's encoding and the log, written on the first run as `replay_bench` writes them and
//! read on each; `RECOVERY_LAUNCH_SECS` (an hour) sets how much flow, and `RECOVERY_ACCOUNTS` the book. The bench's node
//! writes a checkpoint every 1,000 commands, with no chain to wait for, where a trading server waits for each to be
//! final. The games' checkpoint is the newest. Its parent is the newest state at least `DISPUTE_BENCH_INTERVAL` commands
//! (100,000, about 20 minutes of launch flow) before it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::dispute::claims::LogClaims;
use crate::dispute::play::top_points;
use crate::dispute::states::{Follower, States};
use crate::sequencer::recovery_scale::bench::write;
use crate::sequencer::recovery_scale::{Base, env, rss_mib};
use crate::tee::EnclaveKey;

/// Returns the points of a round between commands from `lo` to `hi` commands, with its ends.
fn round(lo: u64, hi: u64) -> Vec<u64> {
    let mut points: Vec<u64> = (0..=16).map(|i| lo + (hi - lo) * i / 16).collect();
    points.dedup();
    points
}

/// Returns each game's time, slowest first.
fn times(mut taken: Vec<Duration>) -> String {
    taken.sort_by(|a, b| b.cmp(a));
    taken.iter().map(|took| format!("{:.1}", took.as_secs_f64())).collect::<Vec<_>>().join(",")
}

#[test]
#[ignore = "the replay dispute's moves on the launch book, for the security model's figures"]
fn dispute_moves_at_launch_flow() {
    let dir = std::path::PathBuf::from(std::env::var("REPLAY_BENCH_DIR").expect("REPLAY_BENCH_DIR"));
    if !dir.join("base.json").exists() {
        write(&dir, Arc::new(EnclaveKey::test_key()));
    }
    let base = Base { encoded: std::fs::read_to_string(dir.join("base.json")).expect("the book's encoding") };
    let followed = Arc::new(States::default());
    // The book stands before the log's first command, at the zero prefix, as a carried genesis does.
    followed.store(0, &base.engine(), ([0; 32], [0; 32]), 0).expect("the book encodes");
    let log = LogClaims::new(&dir.join("log"));
    let started = Instant::now();
    let mut follower = Follower::new(log.clone().with_states(followed.clone()), followed.clone());
    let applied = follower.pass().expect("the follower follows the log");
    // Its engine is no game's: the games' memory is measured without it.
    drop(follower);
    let (held, bytes) = followed.held();
    let checkpoints: Vec<u64> = held.iter().copied().filter(|at| *at > 0).collect();
    println!(
        "BENCH follow commands={applied} s={:.1} states={} state_mb={:.1}",
        started.elapsed().as_secs_f64(),
        checkpoints.len(),
        bytes as f64 / held.len() as f64 / 1e6
    );
    let child = *checkpoints.last().expect("the log holds a checkpoint");
    let interval = env("DISPUTE_BENCH_INTERVAL", 100_000u64);
    // The newest state an interval before, or the oldest the budget left where none is.
    let parent = checkpoints.iter().rev().copied().find(|at| at + interval <= child).unwrap_or(checkpoints[0]);
    println!("BENCH interval parent={parent} child={child} commands={}", child - parent);
    let stored = followed.before(parent).expect("the parent's state");
    let parent_engine = stored.engine().expect("the parent's state decodes");
    drop(followed);
    let positions = round(parent, child);
    let same = std::env::var_os("DISPUTE_BENCH_SAME_INSTRUCTION").is_some();
    // `DISPUTE_BENCH_GAMES` names the group sizes, one process each for a peak that no earlier group's memory raises.
    let groups: Vec<usize> = std::env::var("DISPUTE_BENCH_GAMES")
        .map(|groups| groups.split(',').map(|games| games.parse().expect("a group size")).collect())
        .unwrap_or_else(|_| vec![16, 4, 1]);
    for games in groups {
        // A store holding the parent's state alone, as a trading server's holds it once a challenge arrives: no claims
        // and no state before the command stored by another set.
        let states = Arc::new(States::default());
        let encoding = Instant::now();
        states.store(parent, &parent_engine, (stored.prefix, stored.logged), 0).expect("the parent's state encodes");
        let encoded = encoding.elapsed();
        let log = log.clone().with_states(states.clone());
        // The resident memory is sampled while the games run, so the peak is reported and not what remains after.
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sampler = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut peak = rss_mib();
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    peak = peak.max(rss_mib());
                    std::thread::sleep(Duration::from_millis(100));
                }
                peak
            })
        };
        // Each game runs as the node runs one: a task of the node's runtime whose replays and opening run on its
        // blocking pool (`LogClaims::blocking`), so the threads that hold memory are the pool's, not one a game.
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("the node's runtime");
        let tasks: Vec<_> = (0..games)
            .map(|game| {
                let (log, positions) = (log.clone(), positions.clone());
                // By default each game opens a different instruction. `DISPUTE_BENCH_SAME_INSTRUCTION` sets them all
                // to the checkpoint's last, as challenges of one instruction ask.
                let seq = if same { child - 1 } else { child - 1 - game as u64 };
                runtime.spawn(async move {
                    let started = Instant::now();
                    let between = log
                        .blocking(move |log| log.command_claims(&positions).map(|_| ()))
                        .await
                        .map(|()| started.elapsed())
                        .expect("the first round's claims");
                    // An opening as a move runs it (`dispute::play`): the state before the command, checked against the
                    // agreed claim, then a copy, the command's HALT and the claims on the copy.
                    let opened = Instant::now();
                    log.blocking(move |log| {
                        let (mut engine, _, disputed) = log.before(seq)?;
                        let _ = engine.state_root();
                        let _place = log.replaying();
                        let mut copy = LogClaims::copy(&engine)?;
                        disputed.halt(&mut engine)?;
                        disputed.claims(&mut copy, &top_points(1 << 32))
                    })
                    .await
                    .expect("the command's opening");
                    (between, opened.elapsed())
                })
            })
            .collect();
        let (between, opening): (Vec<_>, Vec<_>) =
            tasks.into_iter().map(|task| runtime.block_on(task).unwrap()).unzip();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let peak = sampler.join().unwrap();
        println!(
            "BENCH games={games} same_instruction={same} keep_s={:.2} between_s=[{}] opening_s=[{}] peak_rss_mib={peak}",
            encoded.as_secs_f64(),
            times(between),
            times(opening),
        );
        // However many games open at once, no more openings than the limit hold an engine.
        assert!(states.most_openings() <= states.replay_limit(), "{} openings held engines", states.most_openings());
    }
}
