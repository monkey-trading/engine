//! A log whose key a daily turn names, for the tests of a turn's `TurnTaken`, its handover and its log
//! check.

use super::*;

/// A staked log with rotation on, a set naming the member key mirrored, and a turn for it mirrored
/// an hour before its boundary, which the returned clock is a second past: the log's directory, the
/// clock, the turn and the member's key.
pub(crate) fn turn_log(name: &str) -> (PathBuf, Arc<TestClock>, u64, AccountId) {
    let (dir, clock, turn, member) = turn_log_under(name, &[], None);
    clock.advance(Duration::from_millis((boundary(turn).unwrap() + 1_000 - clock.now_ms()) as u64));
    (dir, clock, turn, member)
}

/// `turn_log`, with `others` in the set beside the member and the access policy `policy` recorded
/// before rotation, an hour before the turn's boundary.
pub(crate) fn turn_log_under(
    name: &str,
    others: &[SetMember],
    policy: Option<AccessPolicy>,
) -> (PathBuf, Arc<TestClock>, u64, AccountId) {
    let (dir, clock) = staked_log_under(name, Some(FRONTIER), policy.clone());
    let recorded = crate::test_support::classical_dev_operator();
    let turn = draw_turn(&dir, &clock, (recorded, (address(INSTALLED_SEED), None)), others, policy);
    (dir, clock, turn, address(INSTALLED_SEED))
}

/// `turn_log_under`, on a log under `V108` recording the dev config's operator with its ML-DSA-65 key's id, whose set
/// names `member` and whose turn is drawn for it, an hour before the turn's boundary: the log's directory, the clock and
/// the turn.
pub(crate) fn hybrid_turn_log(name: &str, member: AccountId) -> (PathBuf, Arc<TestClock>, u64) {
    hybrid_pair_turn_log(name, (member, None))
}

/// `hybrid_turn_log`, whose set names `member`'s admin key with the ML-DSA-65 key id beside it, if any, as from `V111`.
pub(crate) fn hybrid_pair_turn_log(name: &str, member: (AccountId, Option<B256>)) -> (PathBuf, Arc<TestClock>, u64) {
    let operator = dev_config().operator().unwrap();
    let (dir, clock) = staked_log_recording(name, (Some(FRONTIER), None), operator, |_| {});
    let turn = draw_turn(&dir, &clock, (operator, member), &[], None);
    (dir, clock, turn)
}

/// Turns rotation on in the log in `dir`, which records `recorded`, mirrors a set naming `member`'s admin key, with its
/// ML-DSA-65 key id if any, with `others`, and, an hour before its boundary, a turn for `member`, which it returns,
/// under the access policy `policy`.
fn draw_turn(
    dir: &Path,
    clock: &Arc<TestClock>,
    (recorded, (member, admin_pq_key_id)): (Operator, (AccountId, Option<B256>)),
    others: &[SetMember],
    policy: Option<AccessPolicy>,
) -> u64 {
    let candidate = AccountId([0xc1; 20]);
    let mut seq = recover_installed_under(dir, clock.clone(), recorded, None, policy).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let mut members = vec![SetMember { candidate, admin_key: member, admin_pq_key_id, weight: TokenUnits(1) }];
    members.extend_from_slice(others);
    let effective_at = clock.now_ms() + NOTICE_MS;
    let (block, chain_ref) = (12, "0x02:0".to_owned());
    let adoption =
        RegistryRotationSet { set: 1, epoch: 1, effective_at, quorum: true, members, block, chain_ref, input: None };
    let switch = Command::SwitchRotation {
        enabled: true,
        election_cancelled: false,
        block: 11,
        chain_ref: "0x01:0".into(),
        input: None,
    };
    for cmd in [switch, Command::AdoptRotationSet(adoption)] {
        let events = seq.sequence(cmd).unwrap().expect("admitted");
        assert!(!events.iter().any(|event| matches!(event, Event::ElectionRejected { .. })), "{events:?}");
    }
    let turn = (0..).find(|turn| boundary(*turn).unwrap() > clock.now_ms() + NOTICE_MS + 86_400_000).unwrap();
    let begins = boundary(turn).unwrap();
    clock.advance(Duration::from_millis((begins - 3_600_000 - clock.now_ms()) as u64));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let (reason, block, chain_ref) = (TurnReason::Draw, 13, "0x03:0".to_owned());
    let assignment = RegistryTurn {
        turn,
        set: 1,
        position: 0,
        reason,
        candidate,
        admin_key: member,
        block,
        chain_ref,
        release: None,
        generation: None,
        input: None,
    };
    let events = seq.sequence(Command::AssignTurn(assignment)).unwrap().expect("admitted");
    assert!(matches!(events.last(), Some(Event::TurnAssigned { .. })), "{events:?}");
    seq.flush().unwrap();
    turn
}

/// Recovers the log in `dir` under a config naming `operator`, whose enclave runs `release`.
pub(crate) fn recover_turns(dir: &Path, clock: Arc<TestClock>, operator: Operator, release: B256) -> Sequencer {
    let genesis = finished_genesis(&log_entries(dir));
    let (manifest, _) = watch::channel(Manifest::default());
    let base = sequencer_config(dir, manifest);
    let cfg = SequencerConfig { clock, genesis, operator, turn_release: Some(release), ..base };
    Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), broadcast::channel(16).0, mpsc::unbounded_channel().0)
        .unwrap()
}
