//! Who may deliver secrets to a running node: the key the log records, as this route checks it.

use super::*;

use crate::checkpoints::RegistryOperator;
use crate::secrets::Authority;
use crate::test_support::classical_operator;
use engine_core::election::{RegistryElection, RegistryInstallation};

#[tokio::test]
async fn a_running_node_takes_deliveries_from_the_key_in_effect_and_no_other() {
    let mut node = Node::classical("delivery-authority").await;
    let old = node.state.operator.address;
    let next = SigningKey::from_slice(&[0x55; 32]).unwrap();
    let address = engine_core::eip712::address(next.verifying_key());
    let stranger = AccountId([7; 20]);
    let authority =
        |clock: std::sync::Arc<dyn crate::clock::Clock>, tx: &tokio::sync::mpsc::Sender<_>| Authority::Log {
            tx: tx.downgrade(),
            configured: classical_operator(old),
            installed: None,
            trusted: std::sync::Arc::new(crate::test_support::trusted(clock)),
        };

    let before = authority(node.stamps.clone(), &node.state.tx);
    assert!(before.admits(old).await.unwrap(), "the recorded key");
    assert!(!before.admits(address).await.unwrap(), "a key no rotation names");
    assert!(!before.admits(stranger).await.unwrap(), "a stranger");

    let rotation = node.sign(0, AdminCommand::RotateOperator { address, pq_key_id: None }, NOW + 60_000);
    let (status, _) = node.post("/v1/admin", serde_json::to_value(&rotation).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(before.admits(old).await.unwrap(), "the recorded key during the notice");
    assert!(!before.admits(address).await.unwrap(), "the new key before its notice has run");

    // Once the notice has run the new key is due; the old one still is, until the engine applies a
    // command under the new key, as the admin route takes both.
    node.stamps.advance(Duration::from_millis(after_the_notice() as u64 - NOW as u64));
    let sample = sample_around(node.stamps.as_ref());
    node.state.tx.send(crate::sequencer::Request::TimeSample(sample)).await.unwrap();
    let clock = std::sync::Arc::new(crate::clock::test_clock::TestClock::at(after_the_notice()));
    node.state.clock = clock.clone();
    let due = authority(clock, &node.state.tx);
    assert!(due.admits(address).await.unwrap(), "the new key once it is due");
    assert!(!due.admits(stranger).await.unwrap(), "a stranger once the rotation is due");

    let expires_at = after_the_notice() + 60_000;
    let handover = sign(&next, &node.state.operator, reduce_only(Some(1)), 0, expires_at);
    let (status, _) = node.post("/v1/admin", serde_json::to_value(&handover).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(due.admits(address).await.unwrap(), "the recorded key after the handover");
    assert!(!due.admits(old).await.unwrap(), "the key the log has moved on from");
}

// Rotation turning on records no operator change by itself: until an election is recorded the key
// the log records keeps delivering, and the configured key the log rotated away from does not.
#[tokio::test]
async fn rotation_on_without_an_election_keeps_the_log_key_in_effect() {
    let mut node = Node::staking("delivery-rotation-no-election").await;
    let old = node.state.operator.address;
    let next = SigningKey::from_slice(&[0x55; 32]).unwrap();
    let rotated = engine_core::eip712::address(next.verifying_key());

    // With rotation off the operator rotates to `rotated`, and the log records it once the
    // notice has run and a command applies under the new key.
    let rotation = node.sign(0, AdminCommand::RotateOperator { address: rotated, pq_key_id: None }, NOW + 60_000);
    let (status, _) = node.post("/v1/admin", serde_json::to_value(&rotation).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    node.stamps.advance(Duration::from_millis(after_the_notice() as u64 - NOW as u64));
    let sample = sample_around(node.stamps.as_ref());
    node.state.tx.send(crate::sequencer::Request::TimeSample(sample)).await.unwrap();
    node.state.clock = std::sync::Arc::new(crate::clock::test_clock::TestClock::at(after_the_notice()));
    let handover = sign(&next, &node.state.operator, reduce_only(Some(1)), 0, after_the_notice() + 60_000);
    let (status, _) = node.post("/v1/admin", serde_json::to_value(&handover).unwrap()).await;
    assert_eq!(status, StatusCode::OK);

    // The timelock turns rotation on, with no election recorded.
    let on = Command::SwitchRotation { enabled: true, election_cancelled: false, block: 1, chain_ref: "0xon:0".into() };
    assert_eq!(
        node.state.submit(on).await.unwrap(),
        [Event::RotationSwitched { enabled: true, election_cancelled: false }]
    );

    let authority = Authority::Log {
        tx: node.state.tx.downgrade(),
        configured: classical_operator(old),
        installed: None,
        trusted: std::sync::Arc::new(crate::test_support::trusted(node.state.clock.clone())),
    };
    assert!(authority.admits(rotated).await.unwrap(), "the key the log records");
    assert!(!authority.admits(old).await.unwrap(), "the configured key the log rotated away from");
    assert!(!authority.admits(AccountId([7; 20])).await.unwrap(), "a stranger");

    // A recorded election narrows deliveries to the configured key, but one the registry
    // cancelled before it took effect does not: with no election in effect the log's key stays.
    let elected = engine_core::eip712::address(SigningKey::from_slice(&[0x66; 32]).unwrap().verifying_key());
    let election = Command::ElectOperator(RegistryElection {
        epoch: 1,
        candidate: "0x00000000000000000000000000000000000000c1".parse().unwrap(),
        admin_key: elected,
        admin_pq_key_id: None,
        effective_at: NOW + 3_600_000,
        block: 2,
        chain_ref: "0xelect:0".into(),
    });
    let events = node.state.submit(election).await.unwrap();
    assert!(matches!(events.last(), Some(Event::OperatorElected { .. })), "{events:?}");
    assert!(!authority.admits(elected).await.unwrap(), "the elected key before its time");
    assert!(!authority.admits(rotated).await.unwrap(), "the log's key once an election narrows deliveries");
    assert!(authority.admits(old).await.unwrap(), "the configured key once an election narrows deliveries");

    let off =
        Command::SwitchRotation { enabled: false, election_cancelled: true, block: 3, chain_ref: "0xoff:0".into() };
    assert_eq!(
        node.state.submit(off).await.unwrap(),
        [Event::RotationSwitched { enabled: false, election_cancelled: true }]
    );
    let on =
        Command::SwitchRotation { enabled: true, election_cancelled: false, block: 4, chain_ref: "0xon2:0".into() };
    assert_eq!(
        node.state.submit(on).await.unwrap(),
        [Event::RotationSwitched { enabled: true, election_cancelled: false }]
    );
    assert!(authority.admits(rotated).await.unwrap(), "the recorded key with the election cancelled");
    assert!(!authority.admits(elected).await.unwrap(), "the cancelled election's key");
    assert!(!authority.admits(old).await.unwrap(), "the configured key the log rotated away from");
}

// From `V88` an election waiting behind the last narrows deliveries as the last does: the pending handover is
// the first's, and neither election's key is the one the log records, so only the configured key delivers.
#[tokio::test]
async fn an_election_waiting_behind_the_last_narrows_deliveries() {
    let mut node = Node::staking("delivery-waiting-election").await;
    let old = node.state.operator.address;
    let next = SigningKey::from_slice(&[0x55; 32]).unwrap();
    let rotated = engine_core::eip712::address(next.verifying_key());
    // With rotation off the log rotates to `rotated`, away from the configured key.
    let rotation = node.sign(0, AdminCommand::RotateOperator { address: rotated, pq_key_id: None }, NOW + 60_000);
    let (status, _) = node.post("/v1/admin", serde_json::to_value(&rotation).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    node.stamps.advance(Duration::from_millis(after_the_notice() as u64 - NOW as u64));
    let sample = sample_around(node.stamps.as_ref());
    node.state.tx.send(crate::sequencer::Request::TimeSample(sample)).await.unwrap();
    node.state.clock = std::sync::Arc::new(crate::clock::test_clock::TestClock::at(after_the_notice()));
    let handover = sign(&next, &node.state.operator, reduce_only(Some(1)), 0, after_the_notice() + 60_000);
    let (status, _) = node.post("/v1/admin", serde_json::to_value(&handover).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    let on = Command::SwitchRotation { enabled: true, election_cancelled: false, block: 1, chain_ref: "0xon:0".into() };
    assert_eq!(
        node.state.submit(on).await.unwrap(),
        [Event::RotationSwitched { enabled: true, election_cancelled: false }]
    );

    // The second election is mirrored while the first still waits for its time.
    let elected = |seed: u8| engine_core::eip712::address(SigningKey::from_slice(&[seed; 32]).unwrap().verifying_key());
    for (epoch, seed) in [(1_u64, 0x66_u8), (2, 0x67)] {
        let election = Command::ElectOperator(RegistryElection {
            epoch,
            candidate: AccountId([seed; 20]),
            admin_key: elected(seed),
            admin_pq_key_id: None,
            effective_at: after_the_notice() + epoch as i64 * 3_600_000,
            block: 1 + epoch,
            chain_ref: format!("0xelect:{epoch}"),
        });
        let events = node.state.submit(election).await.unwrap();
        assert!(matches!(events.last(), Some(Event::OperatorElected { .. })), "{events:?}");
    }
    let waiting = node.state.query(|e| e.operator_election().waiting.len()).await.unwrap();
    assert_eq!(waiting, 1, "the first waits behind the last");

    let authority = Authority::Log {
        tx: node.state.tx.downgrade(),
        configured: classical_operator(old),
        installed: None,
        trusted: std::sync::Arc::new(crate::test_support::trusted(node.state.clock.clone())),
    };
    assert!(authority.admits(old).await.unwrap(), "the configured key once elections narrow deliveries");
    assert!(!authority.admits(rotated).await.unwrap(), "the log's key once elections narrow deliveries");
    assert!(!authority.admits(elected(0x66)).await.unwrap(), "the waiting election's key before its time");
    assert!(!authority.admits(elected(0x67)).await.unwrap(), "the last election's key");
}

// The last election, waiting behind the first, names this node's operator the successor as a pending rotation
// to its key does: with rotation turned off before either takes effect, the key the log records still reaches
// into no successor's enclave.
#[tokio::test]
async fn an_election_waiting_to_take_effect_names_this_node_the_successor() {
    let node = Node::staking("delivery-waiting-successor").await;
    let old = node.state.operator.address;
    let elected = |seed: u8| engine_core::eip712::address(SigningKey::from_slice(&[seed; 32]).unwrap().verifying_key());
    let on = Command::SwitchRotation { enabled: true, election_cancelled: false, block: 1, chain_ref: "0xon:0".into() };
    node.state.submit(on).await.unwrap();
    for (epoch, seed) in [(1_u64, 0x66_u8), (2, 0x67)] {
        let election = Command::ElectOperator(RegistryElection {
            epoch,
            candidate: AccountId([seed; 20]),
            admin_key: elected(seed),
            admin_pq_key_id: None,
            effective_at: after_the_notice() + epoch as i64 * 3_600_000,
            block: 1 + epoch,
            chain_ref: format!("0xelect:{epoch}"),
        });
        let events = node.state.submit(election).await.unwrap();
        assert!(matches!(events.last(), Some(Event::OperatorElected { .. })), "{events:?}");
    }
    let off =
        Command::SwitchRotation { enabled: false, election_cancelled: false, block: 4, chain_ref: "0xoff:0".into() };
    node.state.submit(off).await.unwrap();
    let (waiting, rotation) =
        node.state.query(|e| (e.operator_election().waiting.len(), e.operator_bounds().rotation)).await.unwrap();
    assert_eq!((waiting, rotation.map(|rotation| rotation.address)), (1, Some(elected(0x66))));

    let authority = Authority::Log {
        tx: node.state.tx.downgrade(),
        configured: classical_operator(elected(0x67)),
        installed: None,
        trusted: std::sync::Arc::new(crate::test_support::trusted(node.state.clock.clone())),
    };
    assert!(authority.admits(elected(0x67)).await.unwrap(), "the configured key");
    assert!(!authority.admits(old).await.unwrap(), "the key the log records");
}

// An election that took effect, gave way to a signed rotation while rotation was off, and saw
// rotation return is historical: it narrows nothing, and the key the log records keeps delivering.
#[tokio::test]
async fn a_historical_election_does_not_narrow_deliveries_once_rotation_returns() {
    let mut node = Node::staking("delivery-historical-election").await;
    let incumbent = node.state.operator.address;
    let elected_key = SigningKey::from_slice(&[0x55; 32]).unwrap();
    let elected = engine_core::eip712::address(elected_key.verifying_key());
    let next_key = SigningKey::from_slice(&[0x66; 32]).unwrap();
    let next = engine_core::eip712::address(next_key.verifying_key());

    // An election takes effect, and a command under the elected key makes it the one the log
    // records.
    let effective_at = node.elect(elected).await;
    node.pass_the_notice(effective_at).await;
    let handover = sign(&elected_key, &node.state.operator, reduce_only(Some(1)), 0, after_the_notice() + 60_000);
    let (status, _) = node.post("/v1/admin", serde_json::to_value(&handover).unwrap()).await;
    assert_eq!(status, StatusCode::OK);

    // The timelock turns rotation off without cancelling the election, and the operator the
    // election seated rotates the key by a signed command.
    let off =
        Command::SwitchRotation { enabled: false, election_cancelled: false, block: 3, chain_ref: "0xoff:0".into() };
    assert_eq!(
        node.state.submit(off).await.unwrap(),
        [Event::RotationSwitched { enabled: false, election_cancelled: false }]
    );
    let rotate = sign(
        &elected_key,
        &node.state.operator,
        AdminCommand::RotateOperator { address: next, pq_key_id: None },
        1,
        after_the_notice() + 120_000,
    );
    let (status, _) = node.post("/v1/admin", serde_json::to_value(&rotate).unwrap()).await;
    assert_eq!(status, StatusCode::OK);

    // The second notice runs, and a command under the new key records it.
    let later = after_the_notice() + engine_core::operator_bounds::NOTICE_MS + 1_000;
    node.stamps.advance(Duration::from_millis((later - after_the_notice()) as u64));
    let sample = sample_around(node.stamps.as_ref());
    node.state.tx.send(crate::sequencer::Request::TimeSample(sample)).await.unwrap();
    node.state.clock = std::sync::Arc::new(crate::clock::test_clock::TestClock::at(later));
    let handover = sign(&next_key, &node.state.operator, reduce_only(Some(1)), 0, later + 60_000);
    let (status, _) = node.post("/v1/admin", serde_json::to_value(&handover).unwrap()).await;
    assert_eq!(status, StatusCode::OK);

    // Rotation turns back on: the earlier election is historical, and the log's key delivers.
    let on =
        Command::SwitchRotation { enabled: true, election_cancelled: false, block: 4, chain_ref: "0xon2:0".into() };
    assert_eq!(
        node.state.submit(on).await.unwrap(),
        [Event::RotationSwitched { enabled: true, election_cancelled: false }]
    );

    let authority = Authority::Log {
        tx: node.state.tx.downgrade(),
        configured: classical_operator(incumbent),
        installed: None,
        trusted: std::sync::Arc::new(crate::test_support::trusted(node.state.clock.clone())),
    };
    assert!(authority.admits(next).await.unwrap(), "the key the log records");
    assert!(!authority.admits(elected).await.unwrap(), "the superseded election's key");
    assert!(!authority.admits(incumbent).await.unwrap(), "the configured key the log rotated away from");
    assert!(!authority.admits(AccountId([7; 20])).await.unwrap(), "a stranger");
}

// During a promotion's notice the outgoing key still signs admin commands, but the node the rotation
// names takes deliveries only from its own operator, its configured key.
#[tokio::test]
async fn a_named_successor_takes_deliveries_from_its_own_key_and_not_the_outgoing_one() {
    let node = Node::classical("delivery-successor").await;
    let outgoing = node.state.operator.address;
    let own = engine_core::eip712::address(SigningKey::from_slice(&[0x55; 32]).unwrap().verifying_key());
    let successor = Authority::Log {
        tx: node.state.tx.downgrade(),
        configured: classical_operator(own),
        installed: None,
        trusted: std::sync::Arc::new(crate::test_support::trusted(node.stamps.clone())),
    };
    assert!(!successor.admits(own).await.unwrap(), "no rotation names this node yet");

    let rotation = node.sign(0, AdminCommand::RotateOperator { address: own, pq_key_id: None }, NOW + 60_000);
    let (status, _) = node.post("/v1/admin", serde_json::to_value(&rotation).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(successor.admits(own).await.unwrap(), "the named successor's own key, before its notice has run");
    assert!(!successor.admits(outgoing).await.unwrap(), "the outgoing key on its successor");
    assert!(!successor.admits(AccountId([7; 20])).await.unwrap(), "a stranger");
}

// A host that moves the guest's clock past the notice does not bring the new key in: with nothing to
// bound the clock the rotation is not due, and with a sample that disagrees with it neither.
#[tokio::test]
async fn an_unbounded_clock_does_not_bring_a_pending_key_in_early() {
    let node = Node::classical("delivery-untrusted-clock").await;
    let next = engine_core::eip712::address(SigningKey::from_slice(&[0x55; 32]).unwrap().verifying_key());
    let rotation = node.sign(0, AdminCommand::RotateOperator { address: next, pq_key_id: None }, NOW + 60_000);
    let (status, _) = node.post("/v1/admin", serde_json::to_value(&rotation).unwrap()).await;
    assert_eq!(status, StatusCode::OK);

    let moved: std::sync::Arc<dyn crate::clock::Clock> =
        std::sync::Arc::new(crate::clock::test_clock::TestClock::at(after_the_notice()));
    let no_sample = crate::trusted_time::TrustedClock::new(
        moved.clone(),
        tokio::sync::watch::channel(None).1,
        dev_config().time.max_drift,
    );
    let honest_sample = sample_around(node.stamps.as_ref());
    let contradicted = crate::trusted_time::TrustedClock::new(
        moved,
        tokio::sync::watch::channel(Some(honest_sample)).1,
        dev_config().time.max_drift,
    );
    for trusted in [no_sample, contradicted] {
        let authority = Authority::Log {
            tx: node.state.tx.downgrade(),
            configured: classical_operator(node.state.operator.address),
            installed: None,
            trusted: std::sync::Arc::new(trusted),
        };
        assert!(!authority.admits(next).await.unwrap(), "the pending key on the host's word");
        assert!(authority.admits(node.state.operator.address).await.unwrap(), "the recorded key stays");
    }
}

// Under elections each operator's secrets are its own. Once the log records the elected key, that key
// must not reach into the incumbent's enclave, and the incumbent's own still does.
#[tokio::test]
async fn an_elected_key_takes_no_deliveries_on_the_incumbents_node() {
    let mut node = Node::staking("delivery-elected").await;
    let incumbent = node.state.operator.address;
    let next = SigningKey::from_slice(&[0x55; 32]).unwrap();
    let elected = engine_core::eip712::address(next.verifying_key());
    let effective_at = node.elect(elected).await;
    node.pass_the_notice(effective_at).await;
    let authority = Authority::Log {
        tx: node.state.tx.downgrade(),
        configured: classical_operator(incumbent),
        installed: None,
        trusted: std::sync::Arc::new(crate::test_support::trusted(node.state.clock.clone())),
    };
    assert!(!authority.admits(elected).await.unwrap(), "the elected key once it is due");
    assert!(authority.admits(incumbent).await.unwrap(), "this node's own key once the election is due");

    let handover = sign(&next, &node.state.operator, reduce_only(Some(1)), 0, after_the_notice() + 60_000);
    let (status, _) = node.post("/v1/admin", serde_json::to_value(&handover).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!authority.admits(elected).await.unwrap(), "the key the log now records");
    assert!(authority.admits(incumbent).await.unwrap(), "this node's own key after the handover");
}

// A fallback node whose config names the key the registry installed takes deliveries from that key
// alone, from before the log has mirrored the installation through its notice: the failed key it
// replaces reaches into no successor's enclave.
#[tokio::test]
async fn an_installed_successor_takes_deliveries_from_its_own_key_and_not_the_failed_one() {
    let node = Node::staking("delivery-installed").await;
    let failed = node.state.operator.address;
    let own = AccountId([0x55; 20]);
    let progress = Command::StakingProgress {
        block: 10,
        block_hash: engine_core::eip712::B256::repeat_byte(1),
        block_time: Some(NOW - 60_000),
        named_turn: None,
    };
    assert!(
        !node.state.submit(progress).await.unwrap().iter().any(|event| matches!(event, Event::AdminRejected { .. }))
    );
    let authority = |installed| Authority::Log {
        tx: node.state.tx.downgrade(),
        configured: classical_operator(own),
        installed,
        trusted: std::sync::Arc::new(crate::test_support::trusted(node.stamps.clone())),
    };
    let unread = authority(None);
    assert!(!unread.admits(own).await.unwrap(), "a key no registry read names");
    assert!(unread.admits(failed).await.unwrap(), "the key the log records");

    let successor = authority(Some(RegistryOperator { admin_key: own, admin_pq_key_id: None, since: NOW - 30_000 }));
    assert!(successor.admits(own).await.unwrap(), "the installed key before its mirror");
    assert!(!successor.admits(failed).await.unwrap(), "the failed key before the mirror");
    let install = RegistryInstallation {
        candidate: AccountId([0xc2; 20]),
        admin_key: own,
        admin_pq_key_id: None,
        block: 11,
        chain_ref: "0x01:0".into(),
    };
    let events = node.state.submit(Command::InstallOperator(install)).await.unwrap();
    assert!(events.iter().any(|event| matches!(event, Event::OperatorInstalled { .. })), "{events:?}");
    assert!(successor.admits(own).await.unwrap(), "the installed key during its notice");
    assert!(!successor.admits(failed).await.unwrap(), "the failed key during the notice");
    assert!(!successor.admits(AccountId([7; 20])).await.unwrap(), "a stranger");
}

// A signed rotation to another key whose notice has run out, and the registry seating the recorded
// key again before the log's scan reaches it: the recorded key is the one the registry names, so the
// other key reaches into this node's enclave no more.
#[tokio::test]
async fn re_seating_the_recorded_key_takes_deliveries_from_it_and_not_a_due_rotation_to_another() {
    let mut node = Node::staking("delivery-reseated").await;
    let old = node.state.operator.address;
    let next = SigningKey::from_slice(&[0x55; 32]).unwrap();
    let rotated = engine_core::eip712::address(next.verifying_key());
    let progress = Command::StakingProgress {
        block: 10,
        block_hash: engine_core::eip712::B256::repeat_byte(1),
        block_time: Some(NOW - 60_000),
        named_turn: None,
    };
    assert!(
        !node.state.submit(progress).await.unwrap().iter().any(|event| matches!(event, Event::AdminRejected { .. }))
    );
    let rotation = node.sign(0, AdminCommand::RotateOperator { address: rotated, pq_key_id: None }, NOW + 60_000);
    let (status, _) = node.post("/v1/admin", serde_json::to_value(&rotation).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    node.stamps.advance(Duration::from_millis(after_the_notice() as u64 - NOW as u64));
    let sample = sample_around(node.stamps.as_ref());
    node.state.tx.send(crate::sequencer::Request::TimeSample(sample)).await.unwrap();
    let clock = std::sync::Arc::new(crate::clock::test_clock::TestClock::at(after_the_notice()));
    node.state.clock = clock.clone();

    let authority = |installed| Authority::Log {
        tx: node.state.tx.downgrade(),
        configured: classical_operator(old),
        installed,
        trusted: std::sync::Arc::new(crate::test_support::trusted(clock.clone())),
    };
    let unread = authority(None);
    assert!(unread.admits(rotated).await.unwrap(), "the due rotation's key, with no registry read");
    let reseated = authority(Some(RegistryOperator { admin_key: old, admin_pq_key_id: None, since: NOW - 30_000 }));
    assert!(reseated.admits(old).await.unwrap(), "the key the registry seated again");
    assert!(!reseated.admits(rotated).await.unwrap(), "the due rotation's key, which the seating supersedes");
}
