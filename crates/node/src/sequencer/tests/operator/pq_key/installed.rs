//! From `V111` the timelock's installation may pair the address the log records with another ML-DSA-65 key, the
//! fallback for an operator that lost one half: a start under a config naming that exact pair recovers before the log
//! mirrors the installation, and after it, while its notice runs, and one naming another key does not.

use super::*;

#[test]
fn a_start_takes_the_pair_an_installation_moves_the_recorded_address_to() {
    let recorded = dev_config().operator().unwrap();
    let (dir, clock) = staked_log_recording("pq-key-installed-pair", (Some(FRONTIER), None), recorded, |_| {});
    let written = without_journal(log_entries(&dir)).len();
    let (moved, third) = (B256::repeat_byte(0x5e), B256::repeat_byte(0x5f));
    let replacement = Operator { pq_key_id: Some(moved), ..recorded };
    let seated = |pq_key_id, since| {
        Some(RegistryOperator { admin_key: recorded.address, admin_pq_key_id: Some(pq_key_id), since })
    };
    // Refused without the registry's word, when it pairs the address with a third key, and once the log's scan has
    // passed the seating, so the log would hold its mirror.
    for registry in [None, seated(third, FRONTIER), seated(moved, FRONTIER - 1)] {
        let err = recover_installed(&dir, clock.clone(), replacement, registry).err().expect("refused");
        assert!(format!("{err:#}").contains("the log records operator"), "{registry:?}: {err:#}");
    }
    let mut seq = recover_installed(&dir, clock.clone(), replacement, seated(moved, FRONTIER)).unwrap();
    assert_eq!(seq.engine.operator(), Some(&recorded), "the log keeps its pair until the mirror's notice runs");
    assert_eq!(without_journal(log_entries(&dir)).len(), written);

    // Once the log holds the installation, its pending handover names the pair.
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let candidate = AccountId([0xc2; 20]);
    let install = RegistryInstallation {
        candidate,
        admin_key: recorded.address,
        admin_pq_key_id: Some(moved),
        block: 11,
        chain_ref: "0x01:0".into(),
    };
    let events = seq.sequence(Command::InstallOperator(install)).unwrap().expect("admitted");
    assert!(events.iter().any(|event| matches!(event, Event::OperatorInstalled { .. })), "{events:?}");
    seq.flush().unwrap();
    drop(seq);
    drop(recover_installed(&dir, clock.clone(), replacement, None).expect("the pending handover names the pair"));
    let other = Operator { pq_key_id: Some(third), ..recorded };
    let err = recover_installed(&dir, clock, other, None).err().expect("refused");
    assert!(format!("{err:#}").contains("the log records operator"), "{err:#}");
}

// From `V111` a turn names its member's pair, so a config is a turn member's successor only with the ML-DSA-65 key the
// member's set named beside its address.
#[test]
fn a_turns_member_starts_only_under_the_pair_its_set_named() {
    let (member, named) = (address(INSTALLED_SEED), B256::repeat_byte(0x5e));
    let (dir, clock, _) = hybrid_pair_turn_log("pq-key-turn-pair", (member, Some(named)));
    let other =
        Operator { address: member, pq_key_id: Some(B256::repeat_byte(0x5f)), ..dev_config().operator().unwrap() };
    let err = recover_installed(&dir, clock.clone(), other, None).err().expect("refused");
    assert!(format!("{err:#}").contains("the log records operator"), "{err:#}");
    let paired = Operator { pq_key_id: Some(named), ..other };
    drop(recover_installed(&dir, clock, paired, None).expect("the pair the set named"));
}

// An installation seating the recorded pair again, before the log's scan reaches it, supersedes a due rotation of the
// address to another ML-DSA-65 key, whose half is lost: a benchmark hold waits for no snapshot only that pair could sign.
#[test]
fn re_seating_the_recorded_pair_supersedes_a_due_rotation_to_another_ml_dsa_key() {
    let recorded = dev_config().operator().unwrap();
    let (dir, clock) = staked_log_recording("pq-key-reseat-pair", (Some(FRONTIER), None), recorded, |_| {});
    let mut seq = recover_installed(&dir, clock.clone(), recorded, None).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let rotation = AdminCommand::RotateOperator { address: recorded.address, pq_key_id: Some(B256::repeat_byte(0x5e)) };
    let events = seq.sequence(signed_by(&seq, &clock, RECORDED_SEED, rotation)).unwrap().expect("admitted");
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    seq.flush().unwrap();
    drop(seq);
    clock.advance(Duration::from_millis(NOTICE_MS as u64 + 1_000));
    let reseated =
        RegistryOperator { admin_key: recorded.address, admin_pq_key_id: recorded.pq_key_id, since: FRONTIER + 1_000 };
    let mut seq = recover_installed(&dir, clock.clone(), recorded, Some(reseated)).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    assert_eq!(reseated.unscanned(&seq.engine), Some(recorded.address));
    seq.benchmark_sync = true;
    seq.lift_unsigned_hold(clock.now_ms());
    assert!(!seq.benchmark_sync, "a hold waits for a snapshot only the superseded pair could sign");
}
