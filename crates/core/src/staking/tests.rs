//! Tests for MONKEY staking and USDC distributions.

use super::*;
use crate::event::Reject;

fn engine(now: Millis) -> Engine {
    Engine { protocol_version: ProtocolVersion::V25, now, ..Engine::default() }
}

fn config(now: Millis) -> StakingConfig {
    StakingConfig { liquidity_floor: Fixed::from_int(100), epoch_ms: 600_000, start_ms: now, cooldown_ms: 86_400_000 }
}

#[test]
fn initialisation_records_the_config_once_under_v25() {
    let mut engine = engine(1_000);
    engine.init_staking(&config(1_000)).expect("initialises");
    assert_eq!(engine.staking().unwrap().epoch, 0);
    assert_eq!(engine.init_staking(&config(1_000)), Err("staking is already initialised".into()));
}

#[test]
fn initialisation_needs_v25_and_a_config_valid_at_the_sequenced_time() {
    let mut before = Engine { protocol_version: ProtocolVersion::V21, now: 1_000, ..Engine::default() };
    assert_eq!(before.init_staking(&config(1_000)), Err("staking needs protocol V25".into()));

    let mut engine = engine(1_000);
    let late = StakingConfig { start_ms: 999, ..config(1_000) };
    assert!(engine.init_staking(&late).unwrap_err().contains("before the sequenced time"));
    let zero_epoch = StakingConfig { epoch_ms: 0, ..config(1_000) };
    assert!(engine.init_staking(&zero_epoch).unwrap_err().contains("epoch length"));
    let zero_floor = StakingConfig { liquidity_floor: Fixed::ZERO, ..config(1_000) };
    assert!(engine.init_staking(&zero_floor).unwrap_err().contains("liquidity floor"));
}

#[test]
fn stake_and_unstake_mirror_events_once_with_balance_checks() {
    let mut engine = engine(1_000);
    engine.init_staking(&config(1_000)).unwrap();
    let mut events = Events::default();
    engine.stake(AccountId([1; 20]), TokenUnits(500), 1, "0xstake:0", &mut events);
    engine.stake(AccountId([1; 20]), TokenUnits(300), 1, "0xstake:1", &mut events);
    assert_eq!(engine.staked(AccountId([1; 20])), TokenUnits(800));
    engine.stake(AccountId([1; 20]), TokenUnits(1), 1, "0xstake:0", &mut events);
    assert!(matches!(events.last(), Some(Event::StakingRejected { reason: Reject::DuplicateReference, .. })));
    engine.unstake(AccountId([1; 20]), TokenUnits(900), 1, "0xunstake:0", &mut events);
    assert!(matches!(events.last(), Some(Event::StakingRejected { reason: Reject::InsufficientStake, .. })));
    engine.unstake(AccountId([1; 20]), TokenUnits(800), 1, "0xunstake:0", &mut events);
    assert_eq!(engine.staked(AccountId([1; 20])), TokenUnits(0));
    assert!(!engine.staked_balances().contains_key(&AccountId([1; 20])));
}

#[test]
fn stake_and_unstake_refuse_until_initialised() {
    let mut engine = engine(1_000);
    let mut events = Events::default();
    engine.stake(AccountId([1; 20]), TokenUnits(500), 1, "0xstake:0", &mut events);
    assert!(matches!(events.last(), Some(Event::StakingRejected { reason: Reject::StakingNotInitialised, .. })));
    engine.unstake(AccountId([1; 20]), TokenUnits(500), 1, "0xunstake:0", &mut events);
    assert!(matches!(events.last(), Some(Event::StakingRejected { reason: Reject::StakingNotInitialised, .. })));
}

#[test]
fn the_distributable_excess_is_what_the_next_close_reports_and_none_before_staking() {
    let mut engine = engine(1_000);
    assert_eq!(engine.distributable_excess(), None);
    engine.init_staking(&config(1_000)).unwrap();
    engine.house_cash = Fixed::from_int(100);
    assert_eq!(engine.distributable_excess(), Some(Fixed::ZERO), "cash at the floor of 100 leaves nothing");
    engine.house_cash = Fixed::from_int(1_000);
    let predicted = engine.distributable_excess().unwrap();
    assert_eq!(predicted, Fixed::from_int(900));
    let mut events = Events::default();
    engine.now = config(1_000).epoch_end(0);
    engine.finalise_staking(&mut events);
    assert!(
        events.iter().any(|e| matches!(e, Event::DistributionEpochClosed { epoch: 0, excess, .. }
            if excess.0 == (predicted.raw() / USDC_SCALE) as u128)),
        "{events:?}"
    );
}

#[test]
fn an_epoch_above_the_floor_pays_stakers_pro_rata_and_reduces_house_cash() {
    let mut engine = engine(1_000);
    engine.init_staking(&config(1_000)).unwrap();
    engine.house_cash = Fixed::from_int(1_000);
    let mut events = Events::default();
    engine.stake(AccountId([1; 20]), TokenUnits(1), 1, "0xa:0", &mut events);
    engine.stake(AccountId([2; 20]), TokenUnits(3), 1, "0xa:1", &mut events);
    engine.now = config(1_000).epoch_end(0);
    engine.finalise_staking(&mut events);
    // Excess 900 USDC splits 25/75; house cash falls by exactly the allocated total.
    assert_eq!(engine.distribution(AccountId([1; 20])), UsdcUnits(225_000_000));
    assert_eq!(engine.distribution(AccountId([2; 20])), UsdcUnits(675_000_000));
    assert_eq!(engine.house_cash, Fixed::from_int(1_000) - Fixed::from_int(900));
    assert!(events.iter().any(|e| matches!(e, Event::DistributionEpochClosed { epoch: 0, allocated, excess, .. }
            if *allocated == UsdcUnits(900_000_000) && *excess == UsdcUnits(900_000_000))));
    assert_eq!(engine.staking().unwrap().epoch, 1);
}

#[test]
fn an_epoch_at_or_below_the_floor_pays_nothing_and_keeps_house_cash() {
    let mut engine = engine(1_000);
    engine.init_staking(&config(1_000)).unwrap();
    engine.house_cash = Fixed::from_int(100);
    let mut events = Events::default();
    engine.stake(AccountId([1; 20]), TokenUnits(1), 1, "0xa:0", &mut events);
    engine.now = config(1_000).epoch_end(0);
    engine.finalise_staking(&mut events);
    assert_eq!(engine.distribution(AccountId([1; 20])), UsdcUnits(0));
    assert_eq!(engine.house_cash, Fixed::from_int(100));
    assert!(events.iter().any(|e| matches!(e, Event::DistributionEpochClosed { epoch: 0, excess, allocated, .. }
            if *excess == UsdcUnits(0) && *allocated == UsdcUnits(0))));
}

#[test]
fn an_epoch_with_no_stakers_pays_nothing_and_keeps_house_cash() {
    let mut engine = engine(1_000);
    engine.init_staking(&config(1_000)).unwrap();
    engine.house_cash = Fixed::from_int(1_000);
    engine.now = config(1_000).epoch_end(0);
    let mut events = Events::default();
    engine.finalise_staking(&mut events);
    assert_eq!(engine.house_cash, Fixed::from_int(1_000));
    assert!(events.iter().any(|e| matches!(e, Event::DistributionEpochClosed { excess, allocated, .. }
            if *excess == UsdcUnits(900_000_000) && *allocated == UsdcUnits(0))));
}

#[test]
fn unwitnessed_epochs_are_skipped_and_only_the_latest_closes() {
    let mut engine = engine(1_000);
    engine.init_staking(&config(1_000)).unwrap();
    engine.house_cash = Fixed::from_int(1_000);
    let mut events = Events::default();
    engine.stake(AccountId([1; 20]), TokenUnits(1), 1, "0xa:0", &mut events);
    // Jump straight past the ends of epochs 0, 1, and 2.
    engine.now = config(1_000).epoch_end(2);
    engine.finalise_staking(&mut events);
    assert!(events.iter().any(|e| matches!(e, Event::DistributionEpochsSkipped { first: 0, last: 1 })));
    assert!(events.iter().any(|e| matches!(e, Event::DistributionEpochClosed { epoch: 2, .. })));
    // One distribution, for the latest epoch only, not one per elapsed epoch.
    assert_eq!(engine.distribution(AccountId([1; 20])), UsdcUnits(900_000_000));
    assert_eq!(engine.house_cash, Fixed::from_int(100));
    assert_eq!(engine.staking().unwrap().epoch, 3);
}

#[test]
fn sub_usdc_excess_allocates_nothing() {
    let mut engine = engine(1_000);
    engine.init_staking(&config(1_000)).unwrap();
    engine.house_cash = Fixed::from_int(100) + Fixed::from_raw(999);
    let mut events = Events::default();
    engine.stake(AccountId([1; 20]), TokenUnits(1), 1, "0xa:0", &mut events);
    engine.now = config(1_000).epoch_end(0);
    engine.finalise_staking(&mut events);
    // The excess is 999 raw: less than one USDC base unit, so nothing is allocated.
    assert_eq!(engine.distribution(AccountId([1; 20])), UsdcUnits(0));
    assert_eq!(engine.house_cash, Fixed::from_int(100) + Fixed::from_raw(999));
}

#[test]
fn per_staker_flooring_leaves_the_dust_with_the_house() {
    let mut engine = engine(1_000);
    engine.init_staking(&config(1_000)).unwrap();
    // 1,000.002999 in the house: a 900.002999 excess, 900_000_002 whole USDC units.
    engine.house_cash = Fixed::from_int(1_000) + Fixed::from_raw(2_999);
    let mut events = Events::default();
    engine.stake(AccountId([1; 20]), TokenUnits(1), 1, "0:a", &mut events);
    engine.stake(AccountId([2; 20]), TokenUnits(2), 1, "0:b", &mut events);
    engine.now = config(1_000).epoch_end(0);
    engine.finalise_staking(&mut events);
    // A third and two thirds of 900_000_002 floor to 300_000_000 and 600_000_001; the last unit
    // stays with the house.
    assert_eq!(engine.distribution(AccountId([1; 20])), UsdcUnits(300_000_000));
    assert_eq!(engine.distribution(AccountId([2; 20])), UsdcUnits(600_000_001));
    assert_eq!(engine.house_cash(), Fixed::from_int(100) + Fixed::from_raw(1_999));
}

#[test]
fn distribution_keeps_the_floor_as_house_liquidity() {
    let mut engine = engine(1_000);
    engine.init_staking(&config(1_000)).unwrap();
    // A client deep underwater on an open position: NAV counts the unrealised loss as house
    // gain, far above the house cash the vault pays from.
    let spec: crate::market::MarketSpec = serde_json::from_value(serde_json::json!({
        "id": 1, "symbol": "BIG", "asset_class": "crypto", "schedule": { "kind": "always_open" },
        "margin_tiers": [{ "bps": 1_000 }], "spread_tiers": [{ "bps": 0 }],
        "price_rules": { "max_age_ms": 1_000, "max_divergence_bps": 50, "min_sources": 2 },
        "max_slippage_bps": 20, "house_cap_bps": 5_000,
        "financing": { "benchmark": "SOFR", "markup_bps": 0, "day_basis": 365 },
    }))
    .expect("a valid listing");
    let mut market = crate::engine::MarketState::new(spec);
    market.mark = Some(Fixed::from_int(1));
    market.client_qty = Fixed::ONE;
    market.client_cost = Fixed::from_int(10_000);
    engine.markets.insert(1, market);
    engine.house_cash = Fixed::from_int(1_000);
    engine.staked.insert(AccountId([1; 20]), TokenUnits(1));
    assert!(engine.house_nav() > engine.house_cash + Fixed::from_int(9_000));

    let mut events = Events::default();
    engine.now = config(1_000).epoch_end(0);
    engine.finalise_staking(&mut events);
    // Only the excess house cash actually holds above the floor pays: 1,000 − 100, even
    // though NAV is far higher.
    assert_eq!(engine.distribution(AccountId([1; 20])), UsdcUnits(900_000_000));
    assert_eq!(engine.house_cash, Fixed::from_int(100));
    assert!(events.iter().any(|e| matches!(e, Event::DistributionEpochClosed { excess, allocated, .. }
            if *excess == UsdcUnits(900_000_000) && *allocated == UsdcUnits(900_000_000))));
}

#[test]
fn unfinalised_house_principal_stays_locked_from_distributions() {
    let mut engine = engine(1_000);
    engine.init_staking(&config(1_000)).unwrap();
    // 900 of the house cash is principal credited at sequencer confirmation, still waiting
    // for Ethereum finality: `house_capital` refuses to move it, and so does an epoch close.
    engine.house_cash = Fixed::from_int(1_000);
    engine.unfinalised_house_deposits = Fixed::from_int(900);
    engine.staked.insert(AccountId([1; 20]), TokenUnits(1));
    let mut events = Events::default();
    engine.now = config(1_000).epoch_end(0);
    engine.finalise_staking(&mut events);
    assert_eq!(engine.distribution(AccountId([1; 20])), UsdcUnits(0));
    assert_eq!(engine.house_cash, Fixed::from_int(1_000));
    assert!(events.iter().any(|e| matches!(e, Event::DistributionEpochClosed { excess, allocated, .. }
            if *excess == UsdcUnits(0) && *allocated == UsdcUnits(0))));
}

#[test]
fn a_stake_sum_past_u128_is_refused_without_mutation() {
    let mut engine = engine(1_000);
    engine.init_staking(&config(1_000)).unwrap();
    let mut events = Events::default();
    let account = AccountId([1; 20]);
    engine.stake(account, TokenUnits(u128::MAX - 1), 1, "0xmax:0", &mut events);
    engine.stake(account, TokenUnits(2), 1, "0xmax:1", &mut events);
    assert!(matches!(events.last(), Some(Event::StakingRejected { reason: Reject::InvalidAmount, .. })));
    assert_eq!(engine.staked(account), TokenUnits(u128::MAX - 1));
    assert!(!engine.is_staking_credited("0xmax:1"), "a refused stake keeps its reference unspent");
    engine.stake(account, TokenUnits(1), 1, "0xmax:1", &mut events);
    assert!(matches!(events.last(), Some(Event::Staked { .. })));
    assert_eq!(engine.staked(account), TokenUnits(u128::MAX));
    assert!(engine.is_staking_credited("0xmax:1"));
}

#[test]
fn gains_on_unfinalised_trader_deposits_stay_undistributed() {
    let mut engine = engine(1_000);
    engine.init_staking(&config(1_000)).unwrap();
    engine.house_cash = Fixed::from_int(1_000);
    engine.staked.insert(AccountId([1; 20]), TokenUnits(1));
    // A trader holds an unfinalised deposit whose principal can still reverse; its realised gains
    // in house cash are not distributable until the deposit finalises.
    let account = crate::account::Account {
        balance: Fixed::from_int(500),
        unfinalised_deposits: Fixed::from_int(900),
        ..Default::default()
    };
    engine.accounts.insert(AccountId([2; 20]), account);
    let mut events = Events::default();
    engine.now = config(1_000).epoch_end(0);
    engine.finalise_staking(&mut events);
    assert_eq!(engine.distribution(AccountId([1; 20])), UsdcUnits(0));
    assert_eq!(engine.house_cash, Fixed::from_int(1_000));
    assert!(events.iter().any(|e| matches!(e, Event::DistributionEpochClosed { excess, allocated, .. }
        if *excess == UsdcUnits(0) && *allocated == UsdcUnits(0))));
}

#[test]
fn negative_cash_and_reversal_reserves_saturate_without_overflow_or_distributing_insolvent_cash() {
    for (version, cash) in [ProtocolVersion::V28, ProtocolVersion::V29, ProtocolVersion::V30, ProtocolVersion::V75]
        .into_iter()
        .flat_map(|version| [i128::MIN, -1, 0, i128::MAX].into_iter().map(move |cash| (version, cash)))
    {
        let mut engine = engine(1_000);
        engine.protocol_version = version;
        engine.init_staking(&config(1_000)).unwrap();
        if version >= ProtocolVersion::V75 {
            engine.withdrawal_cash = Some(Fixed::from_raw(i128::MAX));
            let time = Some(config(1_000).epoch_end(0));
            let frontier = StakingCheckpoint { block: 1, block_hash: alloy_primitives::B256::repeat_byte(1), time };
            engine.staking.as_mut().unwrap().completed_through = Some(frontier);
        }
        engine.house_cash = Fixed::from_raw(cash);
        engine.staked.insert(AccountId([1; 20]), TokenUnits(1));
        for account in [AccountId([2; 20]), AccountId([3; 20])] {
            engine.accounts.entry(account).or_default().balance = Fixed::from_raw(i128::MIN);
            engine.accounts.get_mut(&account).unwrap().unfinalised_deposits = Fixed::from_raw(i128::MAX);
        }
        engine.now = config(1_000).epoch_end(0);
        let mut events = Events::default();
        engine.finalise_staking(&mut events);
        assert_eq!(engine.distribution(AccountId([1; 20])), UsdcUnits(0));
        assert_eq!(engine.house_cash.raw(), cash);
        assert!(events.iter().any(|event| matches!(
            event,
            Event::DistributionEpochClosed { excess: UsdcUnits(0), allocated: UsdcUnits(0), .. }
        )));
    }
}

#[test]
fn v31_activation_rejects_unrepresentable_inherited_reserves_without_mutation() {
    for (distributed, cash) in [(u128::MAX, 0), (1, i128::MIN)] {
        let mut engine = engine(1_000);
        engine.protocol_version = ProtocolVersion::V30;
        engine.client_auth = Some(crate::auth::ClientAuth::Unsigned);
        engine.operator = Some(crate::auth::Operator {
            address: AccountId([1; 20]),
            chain_id: 1,
            vault: AccountId([2; 20]),
            pq_key_id: None,
        });
        engine.init_staking(&config(1_000)).unwrap();
        engine.staking.as_mut().unwrap().distributed = UsdcUnits(distributed);
        engine.withdrawal_cash = Some(Fixed::from_raw(cash));
        let activation = crate::command::AdminCommand::ActivateProtocol { version: ProtocolVersion::V31 };
        let sequenced =
            crate::command::Sequenced { seq: 0, ts: 1_000, cmd: crate::command::Command::Admin(activation) };
        let events = engine.apply(&sequenced).expect("in sequence");
        assert!(matches!(events.last(), Some(Event::AdminRejected { .. })), "{events:?}");
        assert_eq!(engine.protocol_version, ProtocolVersion::V30);
        assert_eq!(engine.withdrawal_cash, Some(Fixed::from_raw(cash)));
        assert_eq!(engine.staking.as_ref().unwrap().distributed, UsdcUnits(distributed));
    }
}

#[test]
fn v31_reserves_exact_fixed_value_of_usdc_allocations() {
    let mut engine = engine(1_000);
    engine.protocol_version = ProtocolVersion::V31;
    engine.init_staking(&config(1_000)).unwrap();
    engine.house_cash = Fixed::from_raw(101_000_001_000);
    engine.withdrawal_cash = Some(Fixed::from_int(300));
    engine.staked.insert(AccountId([1; 20]), TokenUnits(1));
    engine.now = config(1_000).epoch_end(0);
    engine.finalise_staking(&mut Events::default());
    assert_eq!(engine.distribution(AccountId([1; 20])), UsdcUnits(1_000_001));
    assert_eq!(engine.house_cash, Fixed::from_int(100));
    assert_eq!(engine.withdrawal_cash, Some(Fixed::from_raw(298_999_999_000)));
}

#[test]
fn v31_distribution_cannot_consume_cash_already_reserved_for_immutable_approvals() {
    let mut engine = engine(1_000);
    engine.protocol_version = ProtocolVersion::V31;
    engine.init_staking(&StakingConfig { liquidity_floor: Fixed::from_int(1), ..config(1_000) }).unwrap();
    engine.house_cash = Fixed::from_int(1_000);
    engine.withdrawal_cash = Some(Fixed::from_raw(49_123_456_789));
    engine.staked.insert(AccountId([1; 20]), TokenUnits(1));
    engine.now = config(1_000).epoch_end(0);
    engine.finalise_staking(&mut Events::default());
    assert_eq!(engine.distribution(AccountId([1; 20])), UsdcUnits(48_123_456));
    assert_eq!(engine.withdrawal_cash, Some(Fixed::from_raw(1_000_000_789)));
    assert_eq!(engine.house_cash, Fixed::from_raw(951_876_544_000));
}

#[test]
fn v75_reserves_each_accounts_cash_shortfall_from_house_cash() {
    // House NAV far above house cash, so the cash ceiling alone binds: a client deep underwater on an
    // open position the test accounts do not hold.
    let mut engine = engine(1_000);
    engine.protocol_version = ProtocolVersion::V75;
    engine.init_staking(&config(1_000)).unwrap();
    engine.withdrawal_cash = Some(Fixed::from_int(1_000_000));
    let spec: crate::market::MarketSpec = serde_json::from_value(serde_json::json!({
        "id": 1, "symbol": "BIG", "asset_class": "crypto", "schedule": { "kind": "always_open" },
        "margin_tiers": [{ "bps": 1_000 }], "spread_tiers": [{ "bps": 0 }],
        "price_rules": { "max_age_ms": 1_000, "max_divergence_bps": 50, "min_sources": 2 },
        "max_slippage_bps": 20, "house_cap_bps": 5_000,
        "financing": { "benchmark": "SOFR", "markup_bps": 0, "day_basis": 365 },
    }))
    .expect("a valid listing");
    let mut market = crate::engine::MarketState::new(spec);
    market.mark = Some(Fixed::from_int(1));
    market.client_qty = Fixed::ONE;
    market.client_cost = Fixed::from_int(100_000);
    engine.markets.insert(1, market);
    engine.house_cash = Fixed::from_int(10_000);
    // (cash, unfinalised deposit, what its reversal would leave the house to bear)
    for (cash, locked, shortfall) in
        [(1_000, 900, 0), (500, 900, 400), (0, 900, 900), (-100, 900, 1_000), (-100, 0, 100)]
    {
        let account = crate::account::Account {
            balance: Fixed::from_int(cash),
            unfinalised_deposits: Fixed::from_int(locked),
            ..Default::default()
        };
        engine.accounts.insert(AccountId([2; 20]), account);
        assert!(engine.house_nav() > engine.house_cash + Fixed::from_int(50_000));
        let expected = Fixed::from_int(10_000 - 100 - shortfall);
        assert_eq!(engine.distributable_excess(), Some(expected), "cash {cash}, locked {locked}");
    }
}

#[test]
fn v75_keeps_the_houses_unfinalised_deposits_reserved_whole() {
    // (client unrealised gain, so house NAV binds when positive; the house's unfinalised deposit)
    for (client_gain, house_locked) in [(0, 0), (0, 300), (200, 0), (200, 300)] {
        let mut engine = engine(1_000);
        engine.protocol_version = ProtocolVersion::V75;
        engine.init_staking(&config(1_000)).unwrap();
        engine.withdrawal_cash = Some(Fixed::from_int(1_000_000));
        engine.house_cash = Fixed::from_int(1_000);
        engine.unfinalised_house_deposits = Fixed::from_int(house_locked);
        if client_gain > 0 {
            let spec: crate::market::MarketSpec = serde_json::from_value(serde_json::json!({
                "id": 1, "symbol": "BIG", "asset_class": "crypto", "schedule": { "kind": "always_open" },
                "margin_tiers": [{ "bps": 1_000 }], "spread_tiers": [{ "bps": 0 }],
                "price_rules": { "max_age_ms": 1_000, "max_divergence_bps": 50, "min_sources": 2 },
                "max_slippage_bps": 20, "house_cap_bps": 5_000,
                "financing": { "benchmark": "SOFR", "markup_bps": 0, "day_basis": 365 },
            }))
            .expect("a valid listing");
            let mut market = crate::engine::MarketState::new(spec);
            market.mark = Some(Fixed::from_int(client_gain + 1));
            market.client_qty = Fixed::ONE;
            market.client_cost = Fixed::from_int(1);
            engine.markets.insert(1, market);
        }
        assert_eq!(engine.house_nav(), Fixed::from_int(1_000 - client_gain));
        // The floor is 100: NAV or cash, whichever is lower, less the house's whole unfinalised deposit.
        let expected = Fixed::from_int(1_000 - client_gain - house_locked - 100);
        assert_eq!(engine.distributable_excess(), Some(expected), "gain {client_gain}, locked {house_locked}");
    }
}

#[test]
fn from_v83_a_close_the_mirror_holds_walks_no_account_and_the_closes_it_releases_walk_once() {
    let mut engine = Engine {
        protocol_version: ProtocolVersion::V83,
        now: 1_000,
        withdrawal_cash: Some(Fixed::ZERO),
        ..Engine::default()
    };
    engine.init_staking(&config(1_000)).unwrap();
    let walks = || super::excess::RESERVE_WALKS.get();
    let start = walks();
    // Past the ends of epochs 0 and 1 with no frontier: nothing closes, and no account is walked.
    let mut events = Events::default();
    engine.now = config(1_000).epoch_end(1);
    engine.finalise_staking(&mut events);
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(walks(), start);
    // The frontier passes both ends: both close, in turn, on one walk.
    let through = StakingCheckpoint { block: 1, block_hash: alloy_primitives::B256::ZERO, time: Some(engine.now) };
    engine.staking.as_mut().unwrap().completed_through = Some(through);
    engine.finalise_staking(&mut events);
    let closed: Vec<u64> = events
        .iter()
        .filter_map(|e| match e {
            Event::DistributionEpochClosed { epoch, .. } => Some(*epoch),
            _ => None,
        })
        .collect();
    assert_eq!(closed, [0, 1]);
    assert_eq!(walks(), start + 1);
}
