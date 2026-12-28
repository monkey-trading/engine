//! From `V108`, a handover naming another address alone is refused when it comes due: a turn, a waiting election or an
//! installation. The client request that comes first after it takes a `Tick` at its own stamp ahead of it, which
//! carries the refusal, so the client's reply holds only its own events.

use super::*;

#[test]
fn a_due_turns_refusal_stays_out_of_a_clients_reply() {
    let (dir, clock, turn) = hybrid_turn_log("pq-key-refusal-reply", address(INSTALLED_SEED));
    let mut seq = recover_installed(&dir, clock.clone(), dev_config().operator().unwrap(), None).unwrap();
    // A `Tick` a second before the boundary takes every catch-up and mass event due by then.
    let at = boundary(turn).unwrap();
    clock.advance(Duration::from_millis((at - 1_000 - clock.now_ms()) as u64));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    clock.advance(Duration::from_millis(2_000));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let refused = |event: &Event| matches!(event, Event::TurnRefused { turn: t, .. } if *t == turn);
    a_request_replies_with_its_own_events(&mut seq, &dir, clock.now_ms(), refused);
}

// The earlier of two waiting elections names another address and the later the key in effect, so no key is due to
// move, yet the earlier is refused at the request's stamp.
#[test]
fn a_waiting_elections_refusal_stays_out_of_a_clients_reply() {
    let operator = dev_config().operator().unwrap();
    let elections = [(address(INSTALLED_SEED), 0), (operator.address, 60_000)];
    let (dir, clock) = waiting_elections_of("pq-key-election-reply", operator, elections);
    let mut seq = recover_installed(&dir, clock.clone(), operator, None).unwrap();
    clock.advance(Duration::from_millis(1));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    assert_eq!(seq.engine.due_key(clock.now_ms()), None, "no key is due to move");
    let refused = |event: &Event| matches!(event, Event::ElectionRefused { epoch: 1, .. });
    a_request_replies_with_its_own_events(&mut seq, &dir, clock.now_ms(), refused);
}

#[test]
fn an_installations_refusal_stays_out_of_a_clients_reply() {
    let operator = dev_config().operator().unwrap();
    let (dir, clock) = staked_log_recording("pq-key-installation-reply", (Some(FRONTIER), None), operator, |_| {});
    let mut seq = recover_installed(&dir, clock.clone(), operator, None).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let (candidate, admin_key) = (AccountId([0xc2; 20]), address(INSTALLED_SEED));
    let install = RegistryInstallation {
        candidate,
        admin_key,
        admin_pq_key_id: None,
        block: 11,
        chain_ref: "0x01:0".into(),
        release: None,
        input: None,
    };
    let events = seq.sequence(Command::InstallOperator(install)).unwrap().expect("admitted");
    let Some(Event::OperatorInstalled { effective_at, .. }) = events.last().cloned() else { panic!("{events:?}") };
    clock.advance(Duration::from_millis((effective_at - 1_000 - clock.now_ms()) as u64));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    clock.advance(Duration::from_millis(2_000));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let refused =
        |event: &Event| matches!(event, Event::InstallationRefused { admin_key: key, .. } if *key == admin_key);
    a_request_replies_with_its_own_events(&mut seq, &dir, clock.now_ms(), refused);
}

// ── Helpers ──

/// Sequences a client's request at `now`, when a refusal `refusal` matches is the only thing due, and checks that its
/// reply holds none of it and that a `Tick` at its stamp, logged right before it, carries it.
fn a_request_replies_with_its_own_events(
    seq: &mut Sequencer,
    dir: &Path,
    now: Millis,
    refusal: impl Fn(&Event) -> bool,
) {
    assert!(!seq.engine.mass_event_due(now) && !seq.engine.catch_up_pending(now), "only the refusal is due");
    assert!(seq.engine.handover_refusal_may_be_due(now));
    let cancel = Command::CancelOrder { account: AccountId([9; 20]), order_id: 1, auth: None };
    let events = seq.sequence(cancel.clone()).unwrap().expect("admitted");
    assert!(!events.is_empty() && !events.iter().any(&refusal), "{events:?}");
    seq.flush().unwrap();
    let logged: Vec<_> = log_entries(dir)
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(logged) => Some((logged.sequenced.cmd, logged.events.unwrap_or_default())),
            _ => None,
        })
        .collect();
    let [.., (tick, carried), (last, _)] = logged.as_slice() else { panic!("two commands are logged") };
    assert_eq!((tick, last), (&Command::Tick, &cancel));
    assert!(carried.iter().any(refusal), "{carried:?}");
}
