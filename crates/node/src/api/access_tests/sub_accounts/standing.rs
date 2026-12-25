//! The `V98` dev scenario: a sub-account's standing is its owner's, through the signed routes and the account read
//! on deterministic time. The node's tier table is dev's with thresholds a few fills reach in a day ($200k, $400k
//! and $10M), the activation's benefits, no margin floor, resting-order limits of 2 to 5 and request rates of 100 to
//! 400 a second. The owner opens three sub-accounts and moves cash into them.
//! 1. Its main account and two sub-accounts each sell $150k of ETH, which matures: alone each would be at tier 0,
//!    and together they reach tier 2, which every account's read gives, with tier 2's best-price bound.
//! 2. The first sub-account rests tier 2's four orders and its fifth is refused naming tier 2, while the second
//!    rests its own.
//! 3. The second sub-account buys BTC 25 times, each followed by a 4bp rise: the owner's score reaches a tier, which
//!    every account's read gives, and the main account's next buy pays its add-on.
//! 4. In the next MONKEY period the main account and the first sub-account each lose on BTC: the period's close
//!    allocates the whole budget to the owner, at tier 2's boost of their summed losses.
//! 5. The third sub-account, holding $3,000, ends a period on negative cash after a losing ETH sale, which
//!    forfeits the owner's weight, and in the next a BTC gap closes it out flat: the house's write-off is the owner's
//!    emission debt, charged against what it earned, and the sub-account owes none.
//! 6. The public log replays to the same state, and a restart recovers it.

use engine_core::emissions::{EmissionSchedule, TokenUnits};
use engine_core::toxicity::HORIZON_MS;
use engine_core::types::MarketId;
use engine_core::volume_tier::{
    ACTIVATION_EMISSIONS_BOOSTS_BPS, ACTIVATION_FEE_DISCOUNTS_BPS, ACTIVATION_FINANCING_DISCOUNTS_BPS, MIN_HOLD_MS,
};

use super::super::earned_leverage::wait;
use super::super::spreads::{Operator, fund, price};
use super::super::volume_benefits::tick_at;
use super::*;

const BTC: MarketId = 1;
const ETH: MarketId = 2;
/// The MONKEY period budget, in base units.
const BUDGET: u128 = 9_000_000;
/// Half the markout spread's sampling grid: prices stamped off it leave its spread at the floor.
const OFF_GRID_MS: u64 = 2_500;

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_a_sub_accounts_standing_is_its_owners() {
    let mut genesis = dev_config().genesis;
    let thresholds = [0, 200_000, 400_000, 10_000_000];
    for (at, (tier, threshold)) in genesis.params.volume_tiers.iter_mut().zip(thresholds).enumerate() {
        (tier.threshold, tier.day_divisor, tier.margin_floor_bps) = (Fixed::from_int(threshold), 1, 0);
        (tier.max_resting_orders, tier.requests_per_second) = (at + 2, 100 * (at as u32 + 1));
        tier.fee_discount_bps = ACTIVATION_FEE_DISCOUNTS_BPS[at];
        tier.financing_discount_bps = ACTIVATION_FINANCING_DISCOUNTS_BPS[at];
        tier.emissions_boost_bps = ACTIVATION_EMISSIONS_BOOSTS_BPS[at];
    }
    let mut node = Node::start_recording(
        "sub-account-standing-dev-scenario",
        true,
        true,
        false,
        &genesis,
        ProtocolVersion::LATEST,
        true,
    )
    .await;
    let operator = Operator::serving(&node).await;
    let owner = key(0x97);
    let id = eip712::address(owner.verifying_key());
    node.onboard(&owner).await;
    fund(&node, &owner, 1_000_000).await;
    let recorded = node.state.submit(Command::Admin(AdminCommand::SetSubAccountFactory(factory()))).await.unwrap();
    assert_eq!(recorded, [Event::AdminApplied]);
    let schedule = EmissionSchedule { start_ms: node.clock.now_ms(), period_budget: TokenUnits(BUDGET) };
    operator.applies(&node, AdminCommand::InitEmissions(schedule)).await;
    price(&node, BTC, "100000").await;
    price(&node, ETH, "2500").await;
    let mut subs = Vec::new();
    for (index, cash) in [(0, "200000"), (1, "200000"), (2, "3000")] {
        assert_eq!(open(&node, &owner, index).await.0, StatusCode::OK);
        let sub = factory().address(id, index);
        assert_eq!(transfer(&node, &owner, id, sub, cash).await.0, StatusCode::OK);
        subs.push(sub);
    }
    let [first, second, third] = subs[..] else { unreachable!("three sub-accounts opened") };
    let family = [id, first, second, third];

    // 1. $150k of ETH from each of three accounts, each under tier 1's $200k, reaches tier 2 together.
    for account in [id, first, second] {
        let sold = fill_for(&node, &owner, account, (ETH, Side::Sell, "60"), "2500").await;
        assert!(amount(&sold, "price").mul(Fixed::from_int(60)) < Fixed::from_int(200_000), "{sold}");
    }
    wait(&node, MIN_HOLD_MS as u64).await;
    price(&node, BTC, "100000").await;
    price(&node, ETH, "2500").await;
    let volume = read(&node, id).await["volume"].clone();
    assert_eq!((&volume["tier"], &volume["max_resting_orders"]), (&json!(2), &json!(4)), "{volume}");
    assert!(volume["matured"].as_str().unwrap().parse::<Fixed>().unwrap() >= Fixed::from_int(400_000), "{volume}");
    for account in family {
        assert_eq!(read(&node, account).await["volume"], volume, "{account}");
    }

    // 2. Each account rests its own orders up to tier 2's four.
    for placed in 1..=4 {
        let (status, events) = order_for(&node, &owner, first, (BTC, Side::Buy, "0.01"), limit("50000")).await;
        assert_eq!((status, of_type(&events, "order_accepted").len()), (StatusCode::OK, 1), "{placed}: {events}");
    }
    let (_, events) = order_for(&node, &owner, first, (BTC, Side::Buy, "0.01"), limit("50000")).await;
    let reason = &events[0]["reason"];
    assert_eq!((&reason["kind"], &reason["tier"], &reason["max"]), (&json!("tier_order_limit"), &json!(2), &json!(4)));
    let (_, events) = order_for(&node, &owner, second, (BTC, Side::Buy, "0.01"), limit("50000")).await;
    assert_eq!(of_type(&events, "order_accepted").len(), 1, "the second rests its own: {events}");

    // 3. The second sub-account's toxic buys move the owner's score, and every account pays its add-on.
    wait(&node, OFF_GRID_MS).await;
    let mut mid = Fixed::from_int(100_000);
    price(&node, BTC, &mid.to_string()).await;
    let mut last = Value::Null;
    for _ in 0..25 {
        last = fill_for(&node, &owner, second, (BTC, Side::Buy, "0.1"), &mid.to_string()).await;
        mid += Fixed::from_int(40);
        wait(&node, HORIZON_MS as u64).await;
        price(&node, BTC, &mid.to_string()).await;
    }
    let toxicity = read(&node, id).await["toxicity"].clone();
    assert!(toxicity["add_on_bps"].as_i64().unwrap() > 0, "{toxicity}");
    for account in family {
        assert_eq!(read(&node, account).await["toxicity"], toxicity, "{account}");
    }
    let bought = fill_for(&node, &owner, id, (BTC, Side::Buy, "0.1"), &mid.to_string()).await;
    assert_eq!(bought["spread_bps"], last["spread_bps"], "the main account pays the add-on: {bought}");
    fill_for(&node, &owner, id, (BTC, Side::Sell, "0.1"), &mid.to_string()).await;

    // 4. In the next period, the main account's and the first sub-account's BTC losses earn the owner the whole
    // budget, at tier 2's 25% boost.
    tick_at(&node, schedule.period_end(open_period(&node).await)).await;
    let mut lost = Fixed::ZERO;
    for account in [id, first] {
        lost += lose(&node, &owner, account).await;
    }
    let events = tick_at(&node, schedule.period_end(open_period(&node).await)).await;
    assert_eq!(allocations(&events), [(id, lost.mul_bps(12_500), BUDGET)], "{events:?}");
    let earned = node.state.query(move |engine| engine.emission_earned(id)).await.unwrap();

    // 5. The third sub-account's negative cash forfeits the owner's weight, and its write-off is the owner's debt.
    price(&node, BTC, "100000").await;
    price(&node, ETH, "2500").await;
    fill_for(&node, &owner, third, (BTC, Side::Buy, "0.1"), "100000").await;
    price(&node, BTC, "130000").await;
    fill_for(&node, &owner, third, (ETH, Side::Buy, "4"), "2500").await;
    price(&node, ETH, "1500").await;
    // Quoted below the index, as the stress the fall raises widens the spread.
    fill_for(&node, &owner, third, (ETH, Side::Sell, "4"), "1450").await;
    assert!(amount(&read(&node, third).await, "balance").is_negative(), "the sale leaves it owing");
    let events = tick_at(&node, schedule.period_end(open_period(&node).await)).await;
    assert_eq!(allocations(&events), [], "the period ends on the sub-account's negative cash: {events:?}");
    let events = price(&node, BTC, "105000").await;
    let written_off = events
        .iter()
        .find_map(|event| match event {
            Event::BadDebt { account, amount } if *account == third => Some(*amount),
            _ => None,
        })
        .unwrap_or_else(|| panic!("a write-off: {events:?}"));
    tick_at(&node, schedule.period_end(open_period(&node).await)).await;
    let ledgers = node
        .state
        .query(move |engine| {
            [id, third].map(|account| (engine.emission_debt(account), engine.emission_earned(account)))
        })
        .await
        .unwrap();
    assert_eq!(ledgers, [(written_off, earned - written_off), (Fixed::ZERO, Fixed::ZERO)]);
    assert!(written_off.is_positive() && written_off < earned, "{written_off} {earned}");

    // 6. The public log replays against the enclave's key to the same state, and a restart recovers its root.
    let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: VAULT };
    let signer = AccountId(EnclaveKey::test_key().address());
    let replayed = replay_with_signer(&node.entries(), domain, signer).unwrap().engine;
    let standing = move |engine: &Engine| {
        family.map(|account| {
            let balance = engine.accounts().get(&account).map(|acct| acct.balance);
            (balance, engine.entitlement(account), engine.emission_debt(account), engine.volume_standing(account))
        })
    };
    let live = node.state.query(move |engine| standing(engine)).await.unwrap();
    assert_eq!(live, standing(&replayed));
    let policy = node.state.query(|engine| engine.access_policy().cloned()).await.unwrap();
    let (operator, clock, dir) = (node.state.operator, node.clock.clone(), node.dir.clone());
    let sequencer = node.tasks.remove(1);
    sequencer.abort();
    let _ = sequencer.await;
    drop(node);
    let cfg = crate::sequencer::SequencerConfig {
        access_policy: policy,
        chain_id: 31_337,
        vault: VAULT,
        operator,
        clock,
        genesis: crate::sequencer::genesis_commands(&genesis),
        sub_account_factory: Some(factory()),
        ..sequencer_config(&dir, watch::channel(Manifest::default()).0)
    };
    let enclave = Arc::new(EnclaveKey::test_key());
    let mut recovered =
        Sequencer::recover(cfg, enclave, broadcast::channel(16).0, mpsc::unbounded_channel().0).unwrap();
    assert_eq!(recovered.state_root(), { replayed }.state_root());
}

/// The MONKEY period open now.
async fn open_period(node: &Node) -> u64 {
    node.state.query(|engine| engine.emissions().expect("initialised").period).await.unwrap()
}

/// `owner`'s signed order of `kind` for its account `account`, on that account's nonce, through the order route.
pub(in crate::api::access_tests) async fn order_for(
    node: &Node,
    owner: &SigningKey,
    account: AccountId,
    (market, side, qty): (MarketId, Side, &str),
    kind: OrderKind,
) -> (StatusCode, Value) {
    let (nonce, expires_at) = (next_nonce(node, account).await, node.clock.now_ms() + 60_000);
    let mut request = OrderRequest {
        account,
        client_id: nonce,
        market,
        side,
        qty: qty.parse().unwrap(),
        kind,
        reduce_only: false,
        take_profit: None,
        stop_loss: None,
        trail_bps: None,
        guaranteed_stop: false,
        auth: None,
    };
    let hash = eip712::order_hash(&eip712::domain(31_337, VAULT), &request, nonce, expires_at);
    request.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(owner, &hash), pq: None });
    node.post("/v1/orders", json!(request)).await
}

/// `owner`'s market order for `account` quoted at `quoted`, which must fill; the fill.
pub(in crate::api::access_tests) async fn fill_for(
    node: &Node,
    owner: &SigningKey,
    account: AccountId,
    order: (MarketId, Side, &str),
    quoted: &str,
) -> Value {
    let (status, events) = order_for(node, owner, account, order, market(quoted)).await;
    let fills = of_type(&events, "fill");
    assert_eq!((status, fills.len()), (StatusCode::OK, 1), "{events}");
    fills[0].clone()
}

/// `account` buys 1 BTC at $100,000 and sells it at $99,000; what the sale lost.
async fn lose(node: &Node, owner: &SigningKey, account: AccountId) -> Fixed {
    price(node, BTC, "100000").await;
    fill_for(node, owner, account, (BTC, Side::Buy, "1"), "100000").await;
    price(node, BTC, "99000").await;
    let sold = fill_for(node, owner, account, (BTC, Side::Sell, "1"), "99000").await;
    -amount(&sold, "realised_pnl")
}

/// A limit order at `price`.
fn limit(price: &str) -> OrderKind {
    OrderKind::Limit { price: price.parse().unwrap() }
}

/// `account`'s read.
async fn read(node: &Node, account: AccountId) -> Value {
    node.get(&format!("/v1/accounts/{account}")).await
}

/// The amount at `key` of a JSON answer.
fn amount(value: &Value, key: &str) -> Fixed {
    value[key].as_str().unwrap_or_else(|| panic!("{key}: {value}")).parse().unwrap()
}

/// The allocations among `events`: account, weight and base units.
fn allocations(events: &[Event]) -> Vec<(AccountId, Fixed, u128)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::EmissionAllocated { account, weight, amount, .. } => Some((*account, *weight, amount.0)),
            _ => None,
        })
        .collect()
}
