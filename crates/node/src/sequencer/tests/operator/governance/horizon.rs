//! A passed change refused at the dispute's horizon: it stays due and this process sequences it no more, while the
//! change due behind it applies and sequencing goes on.

use super::*;

use engine_core::governance::VotedChange;
use engine_core::machine::Horizon;

#[test]
fn a_passed_change_refused_at_the_horizon_is_held_while_the_change_behind_it_applies_and_sequencing_goes_on() {
    let (mut seq, dir, clock) = governed_at_latest("vote-horizon", Some(access::policy()));
    // Clients holding BTC, whose close-out check the first change's raised bands walk, one a unit; none holds ETH.
    sequenced(&mut seq, prices(BTC, "100000", clock.now_ms()));
    for seed in 1..=8 {
        fund(&mut seq, seed, 20_000, &format!("dep-{seed}"));
        let events = market_order(&mut seq, seed, BTC, Side::Buy, "0.1", "100000");
        assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    }
    let (applies_at, _) = pass_raise(&mut seq);
    let (behind_at, _) = pass_raise_on(&mut seq, 2, 8);
    assert_eq!(behind_at, applies_at, "both fall due at one stamp, in the order mirrored");
    // Caught up just before the changes fall due, so a command at their stamp carries no mass event.
    clock.advance(Duration::from_millis((applies_at - 1 - clock.now_ms()) as u64));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    clock.advance(Duration::from_millis(1));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    assert!(!seq.engine.mass_event_due(applies_at));
    // A horizon the first change's own work passes, and neither a `Tick` at its stamp nor the change behind it.
    let next = seq.engine.last_seq().map_or(0, |last| last + 1);
    let applying = |pending: &engine_core::governance::PendingChange| {
        let voted = VotedChange { proposal: pending.proposal, command: pending.command.clone() };
        Sequenced { seq: next, ts: applies_at, cmd: Command::ApplyProposal(Box::new(voted)) }
    };
    let [first, behind] = &seq.engine.governance().pending[..] else { panic!("two changes wait") };
    let (first, behind) = (applying(first), applying(behind));
    let tick = Sequenced { cmd: Command::Tick, ..first.clone() };
    let (first_units, fitting) =
        (seq.engine.count_units(&first), seq.engine.count_units(&tick).max(seq.engine.count_units(&behind)));
    assert!(fitting + 4 < first_units, "the rest take {fitting} units and the first change {first_units}");
    seq.engine.set_horizon(Horizon { units: (fitting + first_units) / 2 + 16, reserve: 16 });

    // The first change is refused and stays due, the change behind it applies, and the tick they went ahead of is
    // sequenced.
    let before = log_entries_flushed(&mut seq, &dir).len();
    let events = seq.sequence(Command::Tick).unwrap().expect("admitted");
    assert!(!events.iter().any(|event| matches!(event, Event::TraceHorizonRefused { .. })), "{events:?}");
    let written = log_entries_flushed(&mut seq, &dir);
    let outcomes: Vec<(u64, Vec<Event>)> = written[before..]
        .iter()
        .filter_map(|entry| match entry {
            crate::log::LogEntry::Command(command) => match &command.sequenced.cmd {
                Command::ApplyProposal(voted) => Some((voted.proposal, command.events.clone().unwrap_or_default())),
                _ => None,
            },
            _ => None,
        })
        .collect();
    let [(7, refused), (8, applied)] = &outcomes[..] else { panic!("{outcomes:?} among {:?}", commands(&written)) };
    assert!(matches!(refused[..], [Event::TraceHorizonRefused { boundary: None, .. }]), "{refused:?}");
    assert!(matches!(admin_outcome(applied), Some(Event::AdminApplied)), "{applied:?}");
    let waiting: Vec<u64> = seq.engine.governance().pending.iter().map(|pending| pending.proposal).collect();
    assert_eq!(waiting, [7], "the refused change stays due");
    assert!(!seq.halted());
    // This process sequences it no more.
    let applied = |entries: &[crate::log::LogEntry]| {
        commands(entries).iter().filter(|cmd| matches!(cmd, Command::ApplyProposal(_))).count()
    };
    let before = applied(&written);
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    assert_eq!(applied(&log_entries_flushed(&mut seq, &dir)), before);
}

/// A sequencer on a log at the latest version, under the dev config's hybrid operator key, with rotation on and a
/// rotation set of one member in effect, so votes govern.
pub(super) fn governed_at_latest(name: &str, policy: Option<AccessPolicy>) -> (Sequencer, PathBuf, Arc<TestClock>) {
    let operator = dev_config().operator().unwrap();
    let (dir, clock) = staked_log_recording(name, (Some(FRONTIER), policy.clone()), operator, |_| {});
    let genesis = finished_genesis(&log_entries(&dir));
    let (manifest, _) = watch::channel(Manifest::default());
    let governance = Some(config(3_600_000));
    let cfg = SequencerConfig {
        clock: clock.clone(),
        genesis,
        operator,
        governance,
        access_policy: policy,
        ..sequencer_config(&dir, manifest)
    };
    let (key, frames, alerts) =
        (Arc::new(EnclaveKey::test_key()), broadcast::channel(16).0, mpsc::unbounded_channel().0);
    let mut seq = Sequencer::recover(cfg, key, frames, alerts).unwrap();
    seq.activate_protocol().unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    assert_eq!(seq.engine.protocol_version(), ProtocolVersion::LATEST);
    switch_on(&mut seq);
    // A rotation set of one member whose admin key pairs with an ML-DSA-65 key, as the registry pairs them.
    let member = SetMember {
        candidate: AccountId([0xc1; 20]),
        admin_key: AccountId([0xa1; 20]),
        admin_pq_key_id: Some(B256::repeat_byte(0xa1)),
        weight: TokenUnits(1),
    };
    let now = seq.engine.now();
    let set = RegistryRotationSet {
        set: 1,
        epoch: 1,
        effective_at: now,
        quorum: true,
        members: vec![member],
        block: 11,
        chain_ref: "0x01:1".to_owned(),
        input: None,
    };
    let events = seq.sequence(Command::AdoptRotationSet(set)).unwrap().expect("admitted");
    assert!(matches!(events.last(), Some(Event::RotationSetAdopted { .. })), "{events:?}");
    (seq, dir, clock)
}
