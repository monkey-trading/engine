//! Tests that a member promoted after a strike that left the vault no checkpoint starts through the node from its copy
//! cut back to the genesis end, and records the rollback before any other command.

use super::*;

/// A member promoted after a strike that left the vault no checkpoint starts through the node from its copy. The test
/// cuts the copy back to the seal over the genesis credit, as the promoted start's cut does (`promoted::fixed`). The
/// start then names the rollback's root as the state root its replica stands at, drops the custody cursor that names
/// the commands the cut dropped, and records the rollback as its first command, under its standby key.
#[tokio::test]
async fn a_member_promoted_past_a_strike_that_left_no_checkpoint_starts_from_the_genesis_end() {
    let data = scratch_dir("ready-promoted-genesis-end");
    let log = data.join("log");
    let cfg = unreachable(&data, &log);
    let credit = write_held_log(&cfg).await;
    let commands = |log: &std::path::Path| -> Vec<_> {
        log_entries(log)
            .into_iter()
            .filter_map(|entry| match entry {
                LogEntry::Command(command) => Some(command),
                _ => None,
            })
            .collect()
    };
    let last = commands(&log).last().map(|command| command.sequenced.seq).expect("the outgoing key's commands");
    assert!(last > credit, "the struck epoch sequenced past the genesis");
    // The cut the promoted start makes when the promotion fixed no checkpoint (`promoted::fixed::cut_back`).
    crate::standby::keep_seal_rollback(&log, credit).unwrap();
    crate::standby::cut_to_seal(&log, credit).unwrap();
    let cursor = data.join("custody.json");
    std::fs::write(&cursor, format!(r#"{{"log_seq": {last}}}"#)).unwrap();

    let outgoing = AccountId(EnclaveKey::test_key().address());
    let domain = CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };
    let mut history = crate::history::HistoryPlan::open(&cfg.history).unwrap();
    let stats = Stats::new(&cfg).unwrap();
    let mut follower = Follower::open(&log, 4, domain, outgoing, [outgoing].into(), Some(stats.clone()), |entry| {
        history.observe(entry)
    })
    .unwrap();
    assert_eq!(follower.replica().last_seq(), Some(credit), "the copy ends at the genesis credit");
    let root = follower.state_root();
    let standby = EnclaveKey::generate();
    let promoted = AccountId(standby.address());
    let promotion = crate::standby_key::chain::Promotion {
        turn: 20_400,
        position: 1,
        signer_epoch: 2,
        generation: 9,
        head_seq: 0,
        head_link: B256::ZERO,
        checkpoint_seq: 0,
        checkpoint_root: B256::ZERO,
        at: 0,
        block: 0,
        carried: 20_400,
        struck: true,
    };
    let sealer = MockSealer { launch_digest: DIGEST };
    let sealing = cfg.tee.sealing.as_ref().unwrap();
    let store =
        KeyStore::create(&sealing.dir, &sealer, cfg.file_sha256, 9, KeySet::for_key(&standby).unwrap()).unwrap();
    let ready = Ready {
        setup: Some(setup(&cfg, &data, None, promoted)),
        anchor: None,
        minter_schedule: None,
        staking_terms: None,
        governance_record: None,
        heads: None,
        generations: BTreeMap::new(),
        sample: sample_around(&crate::clock::SystemClock),
        certificates: None,
        promoted: Some(promotion),
        reassigned: None,
    };
    let moved = Moved { after: credit, entries: 0, bytes: 0 };
    let replica = Replica { follower, stats, history, marks: Default::default() };
    let start = Start { replica, store, ready, moved, feeds: None };
    let metrics = Arc::new(Metrics::new());
    let (_layer, alerts) = crate::alerts::channel(crate::alerts::Routes::default(), metrics.clone());
    let mut routing = alerts.spawn(cfg.alerts.episode_quiet, &cfg.alerts.outbox).await.unwrap();
    let delivered = Delivered {
        values: Default::default(),
        version: None,
        answered: None,
        chain_read_keyed: false,
        listener: None,
        authority: None,
        store: None,
        archive: None,
        availability: None,
    };
    let keys = crate::node::KeyStart { mock_launch_digest: Some(DIGEST), ..Default::default() };
    let kept = Arc::default();
    let held = crate::dispute::defend::KeyHeld::default();
    let mut chain_read = false;
    let running = crate::node::serve_node(
        &cfg,
        metrics.clone(),
        Arc::new(crate::clock::SystemClock),
        &mut routing,
        None,
        (&keys, &kept, &held),
        &delivered,
        &mut chain_read,
        Some(Box::new(start)),
        None,
    );
    tokio::pin!(running);
    tokio::select! {
        outcome = &mut running => panic!("the promoted node stopped before its first command: {outcome:?}"),
        () = crate::test_support::wait_for("the first command after the genesis credit", async {
            while !commands(&log).iter().any(|command| command.sequenced.seq == credit + 1) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }) => {}
    }
    let first = commands(&log).into_iter().find(|command| command.sequenced.seq == credit + 1).unwrap();
    let Command::ResumeAfterRollback(rollback) = &first.sequenced.cmd else {
        panic!("the first command records the rollback, not {:?}", first.sequenced.cmd)
    };
    assert_eq!(rollback.checkpoint_seq, credit, "the rollback names the genesis end");
    assert_eq!(rollback.checkpoint_root, root, "the start named the root its replica stands at");
    assert_eq!(first.seal.as_ref().map(|seal| seal.signer), Some(promoted), "sealed by the standby key");
    assert!(!cursor.exists(), "the custody cursor past the cut is dropped");
}

/// Writes the log that `cfg` specifies, in the same way as `write_log`, and returns the seq of the genesis credit. In
/// protocol version `V121` and later, a sequencer holds each checkpoint until the log records the input counters. A
/// trading server's custody watcher records them, but this function runs no custody watcher. The log therefore holds no
/// checkpoint at the genesis credit.
async fn write_held_log(cfg: &NodeConfig) -> u64 {
    let (manifest, _) = tokio::sync::watch::channel(crate::log::Manifest::default());
    let (work, _queued) = tokio::sync::mpsc::channel(256);
    let seq_cfg = crate::sequencer::SequencerConfig {
        genesis: crate::sequencer::genesis_commands(&cfg.genesis),
        vault_custody: true,
        checkpoints: Some(work),
        inputs: crate::sequencer::InputHold::new(None),
        ..crate::test_support::sequencer_config(&cfg.node.log_dir, manifest)
    };
    let (stream, withdrawals) = (tokio::sync::broadcast::channel(16).0, tokio::sync::mpsc::unbounded_channel().0);
    let key = Arc::new(EnclaveKey::test_key());
    let mut seq = crate::sequencer::Sequencer::recover(seq_cfg, key, stream, withdrawals).unwrap();
    seq.activate_protocol().unwrap();
    seq.genesis(&cfg.genesis).unwrap();
    seq.trust(sample_around(&crate::clock::SystemClock)).unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let task = tokio::spawn(seq.run(rx));
    for _ in 0..6 {
        let (reply, applied) = tokio::sync::oneshot::channel();
        tx.send(crate::sequencer::Request::Submit { cmd: Command::Tick, reply: Some(reply) }).await.unwrap();
        applied.await.unwrap();
    }
    drop(tx);
    task.await.unwrap().unwrap();
    let entries = log_entries(&cfg.node.log_dir);
    let credit = entries.iter().find_map(|entry| match entry {
        LogEntry::Command(command) if crate::sequencer::genesis::is_genesis_credit(&command.sequenced.cmd) => {
            Some(command.sequenced.seq)
        }
        _ => None,
    });
    let credit = credit.expect("the genesis credit");
    let checkpoints: Vec<u64> = entries
        .iter()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint.seq),
            _ => None,
        })
        .collect();
    assert!(!checkpoints.contains(&credit), "the counters held the genesis's checkpoint: {checkpoints:?}");
    credit
}
