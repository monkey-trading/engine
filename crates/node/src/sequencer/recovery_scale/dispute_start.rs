//! Times the start of the watcher's dispute follower on a stored log of launch flow, for the security model's figures.
//! It times the follower's first pass from the log's first command. It then times the start from a daily snapshot
//! that the vault vouches for (`watch::dispute::Snapshots::start`), and the first pass from there. Both passes must
//! reach the same claims at the log's last command, which the bench asserts.
//!
//! The bench writes the snapshot once, at the first checkpoint `DISPUTE_START_PERCENT` (90) percent of the way through
//! the log. The member start bench places its snapshot there too. A vault stand-in holds each checkpoint as the log's
//! entry signs it, and the log's last checkpoint is its latest settled one.
//!
//! `REPLAY_BENCH_DIR` holds the book's encoding and the log, which the first run writes as `replay_bench` writes them.
//! `DISPUTE_START_SNAPSHOTS` sets the directory that the snapshot is written to and the start reads it from. It is
//! `dispute-start-snapshots-<percent>` under `REPLAY_BENCH_DIR` by default. The start removes every other snapshot in
//! that directory, so the variable should name a directory of this bench's own.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use alloy::primitives::B256;
use engine_core::types::AccountId;

use crate::dispute::claims::LogClaims;
use crate::dispute::states::{Follower, States};
use crate::log::{Checkpoint, LogEntry, SegmentedLog, Stop};
use crate::sequencer::recovery_scale::bench::write;
use crate::sequencer::recovery_scale::restart::DOMAIN;
use crate::sequencer::recovery_scale::{Base, cpu_secs, env};
use crate::sequencer::replay::ranges::fixture::snapshot_log;
use crate::tee::EnclaveKey;
use crate::watch::dispute::Snapshots;
use crate::watch::dispute::snapshot::{Record, SettledVault};

#[test]
#[ignore = "the watcher's dispute follower's start on the launch book, for the security model's figures"]
fn dispute_start_at_launch_flow() {
    let dir = PathBuf::from(std::env::var("REPLAY_BENCH_DIR").expect("REPLAY_BENCH_DIR"));
    let key = Arc::new(EnclaveKey::test_key());
    if !dir.join("base.json").exists() {
        write(&dir, key.clone());
    }
    let base = Base { encoded: std::fs::read_to_string(dir.join("base.json")).expect("the book's encoding") };
    let log = dir.join("log");
    let last = crate::log::last_checkpoint(&log).expect("the log reads").expect("a checkpoint").seq;
    let percent = env("DISPUTE_START_PERCENT", 90u64);
    let snapshots = std::env::var("DISPUTE_START_SNAPSHOTS")
        .map_or_else(|_| dir.join(format!("dispute-start-snapshots-{percent}")), PathBuf::from);
    if !snapshots.join(crate::daily_snapshots::MANIFEST).exists() {
        let (target, mut taken) = (last * percent / 100, false);
        let signing = crate::daily_snapshots::Signing { key: key.clone(), domain: DOMAIN };
        snapshot_log(base.engine(), &log, (&snapshots, &signing), |checkpoint, _| {
            let due = !taken && checkpoint.seq >= target;
            taken |= due;
            due
        })
        .expect("the snapshot is written");
    }

    // From the log's first command: the book stands before it, as a carried genesis does.
    let (started, cpu) = (Instant::now(), cpu_secs());
    let whole = Arc::new(States::default());
    whole.store(0, &base.engine(), ([0; 32], [0; 32]), 0).expect("the book encodes");
    let commands = Follower::new(LogClaims::new(&log).with_states(whole.clone()), whole.clone()).pass().unwrap();
    let (took, cpu) = (started.elapsed(), cpu_secs() - cpu);
    println!(
        "BENCH dispute_whole commands={commands} s={:.1} commands_per_s={:.0} cpu_s={cpu:.1}",
        took.as_secs_f64(),
        commands as f64 / took.as_secs_f64()
    );
    let expected = LogClaims::new(&log).with_states(whole.clone()).command_claims(&[commands]).unwrap();
    drop(whole);

    // From the snapshot the vault vouches for.
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a runtime");
    let (started, cpu) = (Instant::now(), cpu_secs());
    let states = Arc::new(States::default());
    let client = crate::standby::archive::archive_client(false).expect("an archive client");
    let mut start = Snapshots::new(snapshots, client, Vec::new(), None);
    let vault = Logged { log: log.clone(), key: key.clone(), settled: last };
    let outcome = runtime.block_on(start.start(Some(&vault), (&log, DOMAIN), &states));
    let crate::watch::dispute::snapshot::Start::Pinned(pinned) = outcome else {
        panic!("the snapshot is not taken: {outcome:?}")
    };
    let started_in = started.elapsed();
    let commands_past = Follower::new(LogClaims::new(&log).with_states(states.clone()), states.clone()).pass().unwrap();
    let (took, cpu) = (started.elapsed(), cpu_secs() - cpu);
    assert_eq!(commands_past, commands, "the pass from the snapshot reaches the log's end");
    let reached = LogClaims::new(&log).with_states(states).command_claims(&[commands]).unwrap();
    assert_eq!(reached, expected, "the claims a whole replay reaches");
    println!(
        "BENCH dispute_snapshot position={pinned} commands_past={} start_s={:.1} s={:.1} cpu_s={cpu:.1}",
        commands - pinned,
        started_in.as_secs_f64(),
        took.as_secs_f64()
    );
}

/// A vault stand-in that holds each checkpoint of the log at `log` as the log's entry signs it, signed by `key`'s pair.
/// Its latest settled checkpoint is the one at `settled`.
struct Logged {
    log: PathBuf,
    key: Arc<EnclaveKey>,
    settled: u64,
}

impl SettledVault for Logged {
    async fn settled(&self) -> anyhow::Result<Option<u64>> {
        Ok(Some(self.settled))
    }

    async fn record(&self, seq: u64) -> anyhow::Result<Option<Record>> {
        let Some(checkpoint) = checkpoint_at(&self.log, seq)? else { return Ok(None) };
        let v3 = checkpoint.v3.as_ref().expect("the bench's checkpoints are v3, which carry their prefix");
        let signer: AccountId = checkpoint.signer.parse()?;
        Ok(Some(Record { root: checkpoint.root.parse()?, prefix: v3.prefix, signer, epoch: v3.epoch }))
    }

    async fn pq_key_id(&self, _epoch: u64) -> anyhow::Result<B256> {
        Ok(self.key.pair().pq_key_id)
    }

    async fn signers(&self, _epoch: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        Ok([AccountId(self.key.address())].into())
    }
}

/// Returns the checkpoint entry that the log at `log` holds at `seq`, read from the segment holding that seq, or none
/// where the log holds none there.
/// Error cases:
/// - the log cannot be read
fn checkpoint_at(log: &Path, seq: u64) -> anyhow::Result<Option<Checkpoint>> {
    let mut found = None;
    let read = SegmentedLog::read_span_ahead(log, seq, |entry| match entry {
        LogEntry::Checkpoint(checkpoint) if checkpoint.seq == seq => {
            found = Some(checkpoint);
            Err(Stop.into())
        }
        LogEntry::Command(command) if command.sequenced.seq > seq => Err(Stop.into()),
        _ => Ok(()),
    });
    match read {
        Err(e) if !e.is::<Stop>() => Err(e),
        _ => Ok(found),
    }
}
