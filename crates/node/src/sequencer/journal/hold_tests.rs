//! A clean seal held into place under flow (`hold`): the commands stamped while it signs follow it in the log, every
//! batch they end is staged once it is appended, and the log replays covered by its seals to the last command, its
//! heads at clean seals no more than `CLEAN_INTERVAL` apart.

use std::sync::Arc;

use engine_core::command::Command;
use tokio::sync::{broadcast, mpsc, watch};

use super::hold::CLEAN_INTERVAL;
use crate::clock::test_clock::TestClock;
use crate::log::{LogEntry, Manifest};
use crate::sequencer::pipeline::Batch;
use crate::sequencer::{Expected, Sequencer, SequencerConfig, replay_path_expecting};
use crate::tee::EnclaveKey;
use crate::test_support::{dev_config, log_entries, sample_around, scratch_dir, sequencer_config};

/// A sequencer on `clock` past its genesis, its batches staged at the loop's ends (`stage_or_hold`).
fn sequencer(dir: &std::path::Path, clock: Arc<TestClock>) -> Sequencer {
    let (stream, _) = broadcast::channel(4096);
    // No checkpoint during the flow: each one's seal is clean, and a node's come far apart.
    let manifest = watch::channel(Manifest::default()).0;
    let cfg = SequencerConfig { clock: clock.clone(), checkpoint_every: u64::MAX, ..sequencer_config(dir, manifest) };
    let mut seq = Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), stream, mpsc::unbounded_channel().0)
        .expect("the sequencer recovers");
    let weighting = dev_config().genesis.params.toxicity.notional.expect("the dev config weighs by notional");
    seq.carry_toxicity_notional(weighting).unwrap();
    seq.activate_protocol().unwrap();
    seq.genesis(&dev_config().genesis).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq
}

/// One batch of `ticks` ticks, ended as the loop ends one.
fn batch(seq: &mut Sequencer, ticks: usize) {
    for _ in 0..ticks {
        seq.sequence(Command::Tick).unwrap().expect("a tick is stamped");
    }
    if let Some(release) = seq.stage_or_hold(Batch::default()).unwrap() {
        seq.submit(release).unwrap();
    }
}

#[test]
fn a_clean_seal_is_held_into_place_under_flow_and_the_log_replays_covered() {
    let dir = scratch_dir("journal-hold");
    let clock = Arc::new(TestClock::default());
    let mut seq = sequencer(&dir, clock.clone());
    // Rounds of flow a clean interval apart, each batch following the last at once, so periodic seals float; each
    // round's first batch end asks for a clean seal and holds the batches after it until it is signed.
    for _ in 0..4 {
        clock.advance(CLEAN_INTERVAL);
        for _ in 0..5 {
            batch(&mut seq, 3);
        }
    }
    seq.seal_log_end().unwrap();
    seq.flush().unwrap();
    assert!(!seq.journal.hold_waits.is_empty(), "no clean seal was held into place");
    let entries = log_entries(&dir);
    // Every clean seal's command is the last before it, and the commands it held come after it, as offsets read.
    let mut clean = 0;
    for (index, entry) in entries.iter().enumerate() {
        let LogEntry::Pq(seal) = entry else { continue };
        let before = entries[..index].iter().rev().find_map(|entry| match entry {
            LogEntry::Command(command) => Some(command.sequenced.seq),
            _ => None,
        });
        clean += usize::from(before == Some(seal.seq));
    }
    assert!(clean >= 4, "{clean} clean seals in four rounds of flow");
    let signer = engine_core::types::AccountId(EnclaveKey::test_key().address());
    let identities = [(signer, Expected::Key(EnclaveKey::test_key().pq_public_key().clone()))].into();
    let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: engine_core::types::AccountId([0; 20]) };
    let every = crate::log::SealChecks::Every(crate::log::ReplayWorkers::available());
    for seals in [crate::log::SealChecks::RunEnds, every] {
        let replayed = replay_path_expecting(&dir, Some(domain), Some(signer), seals, &identities).unwrap();
        let cover = replayed.origin.coverage();
        assert_eq!((cover.after, cover.checked), (0, true), "{cover}");
        assert!(replayed.origin.cover().clean().is_some(), "the log's last seal stands clean");
    }
}
