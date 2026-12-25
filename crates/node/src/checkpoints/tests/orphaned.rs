//! An approval a provisional checkpoint covered, then orphaned, releases no signature until a finalized one does.

use super::*;

#[tokio::test]
async fn a_provisional_then_orphaned_approval_never_releases_a_signature() {
    let key = Arc::new(EnclaveKey::test_key());
    let dir = crate::test_support::scratch_dir("checkpoint-finality-release");
    let (work_tx, mut work_rx) = mpsc::channel(64);
    let (signed_tx, mut signed_rx) = mpsc::unbounded_channel();
    let cfg = crate::sequencer::SequencerConfig {
        checkpoints: Some(work_tx),
        ..crate::test_support::sequencer_config(&dir, tokio::sync::watch::channel(crate::log::Manifest::default()).0)
    };
    let mut seq =
        crate::sequencer::Sequencer::recover(cfg, key.clone(), tokio::sync::broadcast::channel(1024).0, signed_tx)
            .unwrap();
    // Before V22, an approval is signed once its checkpoint is posted and reconciled.
    seq.activate_protocol_at(engine_core::protocol::ProtocolVersion::V18).unwrap();
    seq.genesis(&crate::test_support::dev_config().genesis).unwrap();
    seq.trust(crate::test_support::trusted_now()).unwrap();
    while work_rx.try_recv().is_ok() {}
    let posted = seq.last_seq();
    let (tx, rx) = mpsc::channel(64);
    let task = tokio::spawn(seq.run(rx));
    tx.send(Request::CheckpointStatus { latest: None, posted, health: Some(Health::Healthy), lifecycle: None })
        .await
        .unwrap();
    submit(&tx, crate::test_support::deposit(100, "0xfinality-deposit")).await;
    submit(&tx, crate::test_support::withdraw(40)).await;
    let mut work = None;
    while let Ok(queued) = work_rx.try_recv() {
        work = Some(queued);
    }
    let work = work.unwrap();
    assert_eq!(work.deposits, 1, "the vault credit is the checkpoint's one deposit");
    let parent = work.checkpoint.parent.unwrap();
    let state = VaultState {
        height: 0,
        signer: AccountId(key.address()),
        checkpoint: Some((parent.seq, parent.root.to_string())),
        balance: work.liabilities,
        deposits: work.deposits,
        deposited: work.liabilities,
        distributions_paid: Fixed::ZERO,
    };
    let finalized = Arc::new(Mutex::new(state.clone()));
    let chain = Chain {
        state: Arc::new(Mutex::new(state.clone())),
        finalized: Some(finalized.clone()),
        fails: Arc::new(Mutex::new(0)),
        posts: Arc::new(Mutex::new(0)),
        through: Arc::new(Mutex::new(vec![work.liabilities])),
        exit: Arc::new(Mutex::new(false)),
        relayer_balance: Arc::new(Mutex::new(None)),
        refuses: Arc::new(Mutex::new(None)),
    };
    let poster = Poster {
        registry: None,
        chain,
        domain: work.checkpoint.domain.unwrap(),
        signer: AccountId(key.address()),
        retry: Duration::from_millis(1),
        pending_deposits_critical_after: Duration::from_secs(1),
        post_withheld: Default::default(),
        episodes: Default::default(),
        relayer_gas: None,
        struck: Default::default(),
    };
    for orphan in [false, true] {
        if orphan {
            *poster.chain.state.lock().unwrap() = state.clone();
        }
        let (posted, health) = poster.reconcile(&work).await.unwrap();
        assert_eq!((posted, health), (None, Health::Unvalidated));
        tx.send(Request::CheckpointStatus { latest: None, posted, health: Some(health), lifecycle: None })
            .await
            .unwrap();
        sync(&tx).await;
        assert!(signed_rx.try_recv().is_err(), "unfinalized or orphaned inclusion cannot release an approval");
    }
    *finalized.lock().unwrap() = poster.chain.state.lock().unwrap().clone();
    let (posted, health) = poster.reconcile(&work).await.unwrap();
    tx.send(Request::CheckpointStatus { latest: None, posted, health: Some(health), lifecycle: None }).await.unwrap();
    sync(&tx).await;
    let released = signed_rx.try_recv().expect("finalized healthy approval releases");
    assert_eq!(released.approved_seq, Some(work.checkpoint.seq));
    assert_eq!(released.amount, Fixed::from_int(40));
    drop(tx);
    task.await.unwrap().unwrap();
}
