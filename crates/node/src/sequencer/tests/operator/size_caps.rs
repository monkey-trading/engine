//! The size caps and the leaves of their own (`V114`) on a node's sequencer: a listing at every cap lists and one
//! past any cap is refused naming it; a price naming a 33-byte source, a 17 MiB admin command, a 65th benchmark name
//! and a 257-byte reference are each refused naming the cap; six elections queue behind a held staking mirror, each in
//! its leaf, and apply in order as the mirror passes their times; a restart and the log's replay reach the same root.
//! Run by `scripts/dev-operator-election.sh`.

use super::*;

use chrono::{Duration as Days, NaiveDate};
use engine_core::bounds::{
    MAX_BENCHMARK_NAMES, MAX_COMMAND_BYTES, MAX_MARGIN_BANDS, MAX_REFERENCE_BYTES, MAX_SOURCE_NAME_BYTES,
    MAX_SYMBOL_BYTES, check_command_bytes,
};
use engine_core::market::{MarketSpec, Tier};
use engine_core::price::SourceQuote;
use engine_core::protocol::ProtocolVersion;
use engine_core::session::{Period, Schedule, Window};

/// The market the listing at the caps takes, with its ceiling adopted first.
const LISTED: u32 = 4_000;
/// The seeds of the six elected admin keys, each the byte of its ML-DSA-65 key id too.
const ELECTED: [u8; 6] = [0x71, 0x72, 0x73, 0x74, 0x75, 0x76];

#[test]
fn dev_scenario_inputs_past_their_caps_are_refused_and_six_queued_elections_apply_in_order() {
    let operator = dev_config().operator().unwrap();
    let (dir, clock) = staked_log_recording("size-caps", (Some(FRONTIER), None), operator, |_| {});
    let mut seq = recover_installed(&dir, clock.clone(), operator, None).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    assert_eq!(seq.engine.protocol_version(), ProtocolVersion::LATEST);

    // The ceiling for the new market waits out its notice, then the listing at every cap lists.
    let ceiling = seq.engine.close_spread_ceilings().expect("adopted at genesis")[&1];
    let spec = at_caps(&seq);
    let at = clock.now_ms() + NOTICE_MS;
    let adoption = AdminCommand::AdoptCloseSpreadCeiling {
        market: LISTED,
        max_close_spread_bps: ceiling,
        effective_at: at,
        listing: Some(spec.clone()),
    };
    assert_eq!(operate(&mut seq, &clock, adoption), [Event::AdminApplied]);
    clock.advance(Duration::from_millis(u64::try_from(NOTICE_MS).unwrap() + 60_000));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    let past = MarketSpec { symbol: format!("{}Z", spec.symbol), ..spec.clone() };
    let reason = format!("the symbol is over {MAX_SYMBOL_BYTES} bytes");
    assert_eq!(operate(&mut seq, &clock, AdminCommand::UpsertMarket(past)), [Event::AdminRejected { reason }]);
    let past = MarketSpec { margin_tiers: bands(MAX_MARGIN_BANDS + 1), ..spec.clone() };
    let reason = format!("more than {MAX_MARGIN_BANDS} margin bands");
    assert_eq!(operate(&mut seq, &clock, AdminCommand::UpsertMarket(past)), [Event::AdminRejected { reason }]);
    assert_eq!(operate(&mut seq, &clock, AdminCommand::UpsertMarket(spec.clone())), [Event::AdminApplied]);
    assert_eq!(seq.engine.markets()[&LISTED].spec, spec);

    // A price naming a source past its cap stores nothing, and its refusal names the cap.
    let source = "S".repeat(MAX_SOURCE_NAME_BYTES + 1);
    let quotes = vec![SourceQuote { source, mid: "100000".parse().unwrap(), ts: clock.now_ms(), contract: None }];
    let events = seq.sequence(Command::Prices { market: 1, quotes }).unwrap().expect("admitted").to_vec();
    let reason = format!("a quote source's name is over {MAX_SOURCE_NAME_BYTES} bytes");
    assert!(events.contains(&Event::PricesRejected { market: 1, reason }), "{events:?}");

    // A 17 MiB admin command is refused at the node, with nothing logged, as `engine admin` refuses to send one.
    let last = seq.engine.last_seq();
    let notice = AdminCommand::SetNotice { text: "x".repeat(17 * 1024 * 1024) };
    let huge = signed(&seq, &clock, notice);
    assert!(check_command_bytes(&huge).unwrap_err().contains(&format!("over {MAX_COMMAND_BYTES}")));
    assert!(seq.sequence(huge).unwrap().is_none());
    assert_eq!(seq.engine.last_seq(), last);

    // The 65th benchmark name is refused.
    let kept = seq.engine.benchmark_history().len();
    for n in kept..MAX_BENCHMARK_NAMES {
        let rate = AdminCommand::SetBenchmarkRate { benchmark: format!("B{n}"), annual_bps: 100 };
        assert_eq!(operate(&mut seq, &clock, rate), [Event::AdminApplied]);
    }
    let rate = AdminCommand::SetBenchmarkRate { benchmark: "ONE-MORE".into(), annual_bps: 100 };
    let reason = format!("more than {MAX_BENCHMARK_NAMES} benchmark names kept");
    assert_eq!(operate(&mut seq, &clock, rate), [Event::AdminRejected { reason }]);

    // A staking mirror's 257-byte reference is refused before the command acts.
    let chain_ref = "0".repeat(MAX_REFERENCE_BYTES + 1);
    let stake = Command::Stake { account: address(0x99), amount: TokenUnits(1), block: 12, chain_ref, input: None };
    let events = seq.sequence(stake).unwrap().expect("admitted").to_vec();
    let reason = format!("a chain mirror's reference is over {MAX_REFERENCE_BYTES} bytes");
    assert_eq!(events, [Event::InputRefused { reason }]);

    // Six elections queue behind the held mirror: the first five wait behind the last.
    let on = Command::SwitchRotation {
        enabled: true,
        election_cancelled: false,
        block: 13,
        chain_ref: "0x13:0".into(),
        input: None,
    };
    seq.sequence(on).unwrap().expect("admitted");
    let first = clock.now_ms() + NOTICE_MS;
    for (epoch, seed) in (1..).zip(ELECTED) {
        let election = RegistryElection {
            epoch,
            candidate: AccountId([seed; 20]),
            admin_key: address(seed),
            admin_pq_key_id: Some(B256::repeat_byte(seed)),
            effective_at: first + i64::try_from(epoch).unwrap() * 3_600_000,
            block: 13 + epoch,
            chain_ref: format!("0x{seed:x}:0"),
            release: None,
            input: None,
        };
        let events = seq.sequence(Command::ElectOperator(election)).unwrap().expect("admitted").to_vec();
        assert!(matches!(events.last(), Some(Event::OperatorElected { .. })), "{events:?}");
    }
    assert_eq!(seq.engine.operator_election().waiting.len(), ELECTED.len() - 1);

    // The mirror passes one election's time after another, and each takes the role in turn.
    for (epoch, seed) in (1..).zip(ELECTED) {
        let time = first + i64::try_from(epoch).unwrap() * 3_600_000;
        clock.advance(Duration::from_millis(u64::try_from(time + 1 - clock.now_ms()).unwrap()));
        seq.trust(sample_around(clock.as_ref())).unwrap();
        let progress = Command::StakingProgress {
            block: 100 + epoch,
            block_hash: B256::repeat_byte(seed),
            block_time: Some(time),
            named_turn: None,
        };
        seq.sequence(progress).unwrap().expect("admitted");
        seq.sequence(Command::Tick).unwrap().expect("admitted");
        let operator = seq.engine.operator().copied().expect("recorded");
        assert_eq!((operator.address, operator.pq_key_id), (address(seed), Some(B256::repeat_byte(seed))));
    }
    assert!(seq.engine.operator_election().waiting.is_empty());

    // A restart under the last pair, and the log's replay, reach the same root.
    let root = seq.engine.state_root();
    seq.flush().unwrap();
    let pair = seq.engine.operator().copied().expect("recorded");
    drop(seq);
    let mut restarted = recover_installed(&dir, clock.clone(), pair, None).unwrap();
    assert_eq!(restarted.engine.state_root(), root);
    let mut replayed = replay(&log_entries(&dir)).expect("the log replays").engine;
    assert_eq!(replayed.state_root(), root);
    // `engine replay --micro-steps` runs every command again unit by unit, the six elections one a unit.
    crate::micro_steps::replay_scenario(&dir).expect("every command replays unit by unit");
}

// ── Helpers ──

/// The operator signs `command` as the next admin command, returning the engine's events.
fn operate(seq: &mut Sequencer, clock: &TestClock, command: AdminCommand) -> Vec<Event> {
    let signed = signed(seq, clock, command);
    seq.sequence(signed).unwrap().expect("admitted").to_vec()
}

/// `command` as the dev operator's pair signs it, at its next nonce.
fn signed(seq: &Sequencer, clock: &TestClock, command: AdminCommand) -> Command {
    signed_by(seq, clock, RECORDED_SEED, command)
}

/// `LISTED`, a copy of BTC-USD on a New York calendar with its symbol, weekly windows, closed dates, dated closures,
/// special sessions and margin and spread bands at their caps.
fn at_caps(seq: &Sequencer) -> MarketSpec {
    use engine_core::bounds::{
        MAX_CLOSED_DATES, MAX_DATED_CLOSURES, MAX_SPECIAL_SESSIONS, MAX_SPREAD_BANDS, MAX_WEEKLY_WINDOWS,
    };
    let btc = seq.engine.markets()[&1].spec.clone();
    let day = |n: u32| ["Mon", "Tue", "Wed", "Thu", "Fri"][n as usize % 5];
    let windows = (0..MAX_WEEKLY_WINDOWS as u32)
        .map(|n| Window {
            open: format!("{} {:02}:00", day(n), n / 5).parse().unwrap(),
            close: format!("{} {:02}:30", day(n), n / 5).parse().unwrap(),
        })
        .collect();
    let tuesday = NaiveDate::from_ymd_opt(2027, 1, 5).unwrap();
    let closed_dates = (0..MAX_CLOSED_DATES as i64).map(|n| tuesday + Days::weeks(n)).collect();
    let monday = NaiveDate::from_ymd_opt(2028, 1, 3).unwrap();
    let period = |date: NaiveDate, from: u32, to: u32| Period {
        from: date.and_hms_opt(from, 0, 0).unwrap(),
        to: date.and_hms_opt(from, to, 0).unwrap(),
    };
    let closures = (0..MAX_DATED_CLOSURES as i64).map(|n| period(monday + Days::weeks(n), 0, 10)).collect();
    let sunday = NaiveDate::from_ymd_opt(2027, 1, 3).unwrap();
    let special_sessions = (0..MAX_SPECIAL_SESSIONS as i64).map(|n| period(sunday + Days::weeks(n), 12, 30)).collect();
    let spread_tiers = (1..=MAX_SPREAD_BANDS as i64)
        .map(|n| {
            let up_to = (n < MAX_SPREAD_BANDS as i64).then(|| Fixed::from_int(n * 1_000_000));
            engine_core::spread_tier::SpreadTier::tenths(up_to, 10 + n)
        })
        .collect();
    MarketSpec {
        id: LISTED,
        symbol: format!("{:Z<MAX_SYMBOL_BYTES$}", "CAP"),
        schedule: Schedule::Weekly {
            tz: chrono_tz::America::New_York,
            windows,
            closed_dates,
            closures,
            special_sessions,
        },
        margin_tiers: bands(MAX_MARGIN_BANDS),
        spread_tiers,
        weekend_margin_bps: 0,
        guaranteed_stop: None,
        ..btc
    }
}

/// `count` margin bands, each $1M wide, the last unbounded.
fn bands(count: usize) -> Vec<Tier> {
    (1..=count as i64)
        .map(|n| Tier { up_to: (n < count as i64).then(|| Fixed::from_int(n * 1_000_000)), bps: 100 + n })
        .collect()
}
