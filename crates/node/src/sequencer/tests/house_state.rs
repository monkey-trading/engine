//! The parameters, pending listing notices, from `V62` the house's loss over the trailing day, and
//! latest checkpoint `GET /v1/house/state` answers from memory: before any exists, as the log sets and
//! replaces them, and across a restart.

use super::*;

use engine_core::eip712;
use engine_core::holding_fee::{CurvePoint, DEFAULT_PROFIT_FEE_CURVE};
use engine_core::listing_bounds::ListingNotice;
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::spread_tier::SpreadTier;
use k256::ecdsa::SigningKey;

use crate::admin::sign;
use crate::clock::Clock;
use crate::sequencer::house::HouseState;

const START: Millis = 1_792_530_000_000;

/// What the sequencer would answer a read with now, once the batch is flushed.
fn read(seq: &mut Sequencer) -> HouseState {
    let (reply, mut answer) = oneshot::channel();
    seq.house.wait(reply);
    seq.flush().unwrap();
    answer.try_recv().expect("a flush answers the waiting read")
}

/// A sequencer recovered from the log in `dir` on a test clock, with genesis run when `genesis`.
fn start(dir: &Path, clock: &Arc<TestClock>, genesis: bool) -> Sequencer {
    let finished = finished_genesis(&log_entries(dir));
    let cfg = SequencerConfig {
        clock: clock.clone(),
        genesis: finished,
        ..sequencer_config(dir, watch::channel(Manifest::default()).0)
    };
    let mut seq = Sequencer::recover(
        cfg,
        Arc::new(EnclaveKey::test_key()),
        broadcast::channel(16).0,
        mpsc::unbounded_channel().0,
    )
    .unwrap();
    if genesis {
        seq.activate_protocol().unwrap();
        seq.genesis(&dev_config().genesis).unwrap();
    }
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq
}

/// The operator signs `params` as the next admin command, returning the engine's events.
fn set_params(seq: &mut Sequencer, clock: &TestClock, params: ProtocolParams) -> Vec<Event> {
    operate(seq, clock, AdminCommand::SetParams(params))
}

/// The operator signs `command` as the next admin command, returning the engine's events.
fn operate(seq: &mut Sequencer, clock: &TestClock, command: AdminCommand) -> Vec<Event> {
    let key = SigningKey::from_slice(&[0x42; 32]).unwrap();
    let nonce = seq.engine.next_request_nonce(eip712::address(key.verifying_key()));
    let signed = sign(&key, &seq.operator, command, nonce, clock.now_ms() + 150_000);
    seq.sequence(Command::SignedAdmin(Box::new(signed))).unwrap().expect("admitted").to_vec()
}

/// The seq of the last command in `dir`'s log that is a `SetParams`, rejected or not.
fn last_set_params(dir: &Path) -> u64 {
    let logged = log_entries(dir);
    let mut sets = logged.iter().filter_map(|entry| match entry {
        LogEntry::Command(c) if crate::sequencer::house::set_params_of(&c.sequenced.cmd).is_some() => {
            Some(c.sequenced.seq)
        }
        _ => None,
    });
    sets.next_back().expect("the log holds a SetParams")
}

/// The stream's message for the last checkpoint in `dir`'s log, as it encodes.
fn logged_checkpoint(dir: &Path) -> String {
    log_messages(dir, Offset::start_of(0))
        .into_iter()
        .rfind(|message| message.contains(r#""type":"checkpoint""#))
        .expect("the log holds a checkpoint")
}

#[test]
fn a_log_with_no_command_has_neither_parameters_nor_a_checkpoint() {
    let dir = scratch_dir("house-state-empty");
    let (mut seq, _) = try_recover(&dir, &ClientAuth::Unsigned);
    let state = read(seq.as_mut().unwrap());
    let expected = serde_json::json!({
        "seq": null, "params": null, "params_notice": null, "listing_notices": {}, "checkpoint": null
    });
    assert_eq!(serde_json::to_value(state).unwrap(), expected);
}

#[test]
fn the_parameters_carry_the_seq_that_set_them_and_a_later_set_params_replaces_them() {
    let dir = scratch_dir("house-state-params");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    let state = read(&mut seq);
    let genesis_seq = last_set_params(&dir);
    // The latest protocol scores toxicity, so the read states the score's constants.
    assert_eq!(state.score_rules, Some(engine_core::toxicity::SCORE_RULES));
    let at = state.params.expect("genesis sets the parameters");
    assert_eq!((at.seq, &at.params), (Some(genesis_seq), seq.engine.params().unwrap()));
    assert_eq!(state.seq, seq.engine.last_seq());

    let mut replacement = at.params.clone();
    replacement.house_total_cap_bps += 100;
    assert_eq!(set_params(&mut seq, &clock, replacement.clone()), [Event::AdminApplied]);
    let replaced_at = seq.engine.last_seq().unwrap();
    assert!(replaced_at > genesis_seq);
    let state = read(&mut seq);
    let at = state.params.unwrap();
    assert_eq!((at.seq, at.params, state.seq), (Some(replaced_at), replacement.clone(), Some(replaced_at)));

    // A rejected SetParams changes nothing, so the seq stays with the parameters in force.
    let mut invalid = replacement.clone();
    invalid.stress_levels.clear();
    let events = set_params(&mut seq, &clock, invalid);
    assert!(matches!(&events[..], [Event::AdminRejected { .. }]), "{events:?}");
    let state = read(&mut seq);
    let at = state.params.unwrap();
    assert_eq!((at.seq, at.params), (Some(replaced_at), replacement));
    assert!(state.seq > Some(replaced_at));
}

#[test]
fn the_checkpoint_is_the_latest_one_logged_in_the_streams_form_and_none_before_the_first() {
    let dir = scratch_dir("house-state-checkpoint");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, false);
    seq.sequence(deposit(100, "dep-1")).unwrap();
    assert!(read(&mut seq).checkpoint.is_none(), "no command has reached a checkpoint yet");

    seq.checkpoint().unwrap();
    let first = read(&mut seq).checkpoint.expect("a checkpoint was logged");
    assert_eq!(serde_json::to_string(&first).unwrap(), logged_checkpoint(&dir));
    assert_eq!(first.offset.seq, seq.engine.last_seq().unwrap());

    seq.sequence(deposit(5, "dep-2")).unwrap();
    seq.checkpoint().unwrap();
    let second = read(&mut seq).checkpoint.unwrap();
    assert!(second.offset > first.offset);
    assert_eq!(serde_json::to_string(&second).unwrap(), logged_checkpoint(&dir));
}

#[test]
fn a_restart_restores_the_parameters_seq_and_the_checkpoint_from_the_replay_it_runs() {
    let dir = scratch_dir("house-state-restart");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    let mut replacement = seq.engine.params().unwrap().clone();
    replacement.house_total_cap_bps += 100;
    assert_eq!(set_params(&mut seq, &clock, replacement), [Event::AdminApplied]);
    seq.checkpoint().unwrap();
    // Commands after the checkpoint leave it behind the head, and the restart must find it there; the
    // schedule checkpoints every few commands, so go on until one lands without a checkpoint.
    let mut before = read(&mut seq);
    for n in 0.. {
        seq.sequence(deposit(100, &format!("dep-{n}"))).unwrap();
        before = read(&mut seq);
        if before.checkpoint.as_ref().is_some_and(|checkpoint| checkpoint.offset.seq < before.seq.unwrap()) {
            break;
        }
    }
    assert_eq!(before.params.as_ref().map(|at| at.seq), Some(Some(last_set_params(&dir))));
    drop(seq);

    let mut recovered = start(&dir, &clock, false);
    let after = read(&mut recovered);
    assert_eq!(serde_json::to_value(after).unwrap(), serde_json::to_value(before).unwrap());
}

#[test]
fn a_pending_listing_notice_is_listed_in_the_market_reads_units_and_across_a_restart() {
    let dir = scratch_dir("house-state-listing-notice");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    assert!(read(&mut seq).listing_notices.is_empty());
    let doubled = seq.engine.markets()[&1]
        .spec
        .spread_tiers
        .iter()
        .map(|tier| SpreadTier::tenths(tier.up_to, tier.tenth_bps() * 2))
        .collect();
    let effective_at = clock.now_ms() + NOTICE_MS + 60_000;
    let notice = ListingNotice {
        spread_tiers: Some(doubled),
        margin_tiers: None,
        markup_bps: None,
        weekend_margin_bps: None,
        price_rules: None,
        effective_at,
        min_level_distance_bps: Some(45),
        contracts: None,
        guaranteed_stop: None,
        sources: None,
    };
    let events = operate(&mut seq, &clock, AdminCommand::AnnounceListing { market: 1, notice: notice.clone() });
    assert_eq!(events, [Event::AdminApplied]);
    let state = read(&mut seq);
    // The market's knock-outs move with it, so each carries the same notice.
    assert_eq!(state.listing_notices.get(&1), Some(&notice));
    assert!(state.listing_notices.values().all(|listed| *listed == notice));
    let listed = serde_json::to_value(read(&mut seq)).unwrap();
    assert_eq!(listed["listing_notices"]["1"]["spread_tiers"][0]["tenth_bps"], 40, "{listed}");
    assert_eq!(listed["listing_notices"]["1"]["min_level_distance_bps"], 45, "{listed}");
    drop(seq);

    let mut recovered = start(&dir, &clock, false);
    assert_eq!(read(&mut recovered).listing_notices.get(&1), Some(&notice));
}

#[test]
fn a_pending_parameter_notice_and_the_profit_fee_curve_are_listed_and_kept_across_a_restart() {
    let dir = scratch_dir("house-state-params-notice");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    let state = serde_json::to_value(read(&mut seq)).unwrap();
    assert_eq!(state["params_notice"], serde_json::Value::Null, "{state}");
    let curve = serde_json::to_value(DEFAULT_PROFIT_FEE_CURVE).unwrap();
    assert_eq!(state["params"]["profit_fee_curve"], curve, "{state}");
    let raised: Vec<CurvePoint> = DEFAULT_PROFIT_FEE_CURVE
        .iter()
        .map(|point| CurvePoint { fee_bps: point.fee_bps.max(2_000), ..*point })
        .collect();
    let notice = ParamsNotice {
        profit_fee_bps: Some(1_200),
        closeout_level_bps: None,
        stress: None,
        profit_fee_curve: Some(raised),
        volume_tiers: None,
        rollover: None,
        corporate_bounds: None,
        portfolio_grid: None,
        options: None,
        binaries: None,
        pre_open: None,
        effective_at: clock.now_ms() + NOTICE_MS + 60_000,
        score_tiers: None,
    };
    let events = operate(&mut seq, &clock, AdminCommand::AnnounceParams(notice.clone()));
    assert_eq!(events, [Event::AdminApplied]);
    assert_eq!(read(&mut seq).params_notice, Some(notice.clone()));
    let listed = serde_json::to_value(read(&mut seq)).unwrap();
    assert_eq!(listed["params_notice"]["profit_fee_curve"][9]["fee_bps"], 2_000, "{listed}");
    drop(seq);

    let mut recovered = start(&dir, &clock, false);
    assert_eq!(read(&mut recovered).params_notice, Some(notice));
}

#[test]
fn from_v81_the_house_lists_the_portfolio_grid_in_force_and_a_pending_grid_notice() {
    let dir = scratch_dir("house-state-portfolio-grid");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    let launch = dev_config().genesis.params.portfolio_grid.into_inner();
    let state = serde_json::to_value(read(&mut seq)).unwrap();
    assert_eq!(state["params"]["portfolio_grid"], serde_json::to_value(&launch).unwrap(), "{state}");
    assert_eq!(state["params"]["portfolio_grid"]["groups"][0]["members"][1]["market"], 2, "{state}");
    // A notice raises the group's floor share and a residual shock, within their launch bounds.
    let mut raised = launch.clone();
    raised.groups[0].floor_share_bps = 6_000;
    raised.groups[0].members[0].residual_shock_bps = 30;
    let notice = ParamsNotice {
        profit_fee_bps: None,
        closeout_level_bps: None,
        stress: None,
        profit_fee_curve: None,
        volume_tiers: None,
        rollover: None,
        corporate_bounds: None,
        portfolio_grid: Some(raised.clone()),
        options: None,
        binaries: None,
        pre_open: None,
        effective_at: clock.now_ms() + NOTICE_MS + 60_000,
        score_tiers: None,
    };
    let events = operate(&mut seq, &clock, AdminCommand::AnnounceParams(notice.clone()));
    assert_eq!(events, [Event::AdminApplied]);
    let listed = serde_json::to_value(read(&mut seq)).unwrap();
    assert_eq!(listed["params_notice"]["portfolio_grid"], serde_json::to_value(&raised).unwrap(), "{listed}");
    assert_eq!(listed["params"]["portfolio_grid"], serde_json::to_value(&launch).unwrap(), "{listed}");
    drop(seq);

    let mut recovered = start(&dir, &clock, false);
    assert_eq!(read(&mut recovered).params_notice, Some(notice));
}

#[test]
fn from_v62_the_house_states_loss_over_the_trailing_day_starts_at_zero_with_the_level_it_sets() {
    let dir = scratch_dir("house-state-loss");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    // An idle house has lost nothing since the activation that starts the window.
    let state = read(&mut seq);
    let reading = state.house_loss.expect("the latest protocol reads the loss");
    assert_eq!((reading.loss, reading.level), (Fixed::ZERO, 0));
    assert!(reading.since <= seq.engine.now(), "{reading:?}");
    let expected = serde_json::json!({"loss": "0", "since": reading.since, "level": 0});
    assert_eq!(serde_json::to_value(&state).unwrap()["house_loss"], expected);
}
