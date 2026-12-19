//! The witness dev scenario (`scripts/dev-witness.sh`), from `V113`, on a dev node on deterministic time through the
//! signed API. The node starts under `V112`, so its log activates `V113` on a populated book.
//!
//! 1. An owner opens two sub-accounts and funds one, the owner, the sub-account and a second wallet trade BTC, the
//!    owner rests an ETH limit, and the second wallet bets on a BTC daily strike once the operator sets a level.
//! 2. `V113` activates and writes the count leaf of each account with orders, markouts or bets, one account a unit.
//! 3. The book trades on: BTC is priced each second, which gives it a markout spread, the sub-account adds, prices
//!    take the markouts due and fill the limit, the second wallet bets again and the owner withdraws.
//! 4. `engine replay --micro-steps --witness` runs every unit after the activation's again from a pruned witness of the
//!    list an honest side posts, padded with a genuine account and an address that holds none, to the claim the whole
//!    replay reaches; it refuses the activation's count walk, which no root before it bounds, and units that change
//!    custody state.
//! 5. Witnesses each missing an owner, an order, a position, a request nonce, a markout, a markout spread, a bet holding
//!    and a queued withdrawal are refused, or reach the same claim, outside the activation's count walk, whose units a
//!    step refuses.
//! 6. The public log replays, and a restart recovers its root.

use engine_core::binary::VolChange;
use engine_core::command::{AdminCommand, OrderRequest};
use engine_core::toxicity::HORIZON_MS;
use engine_core::types::MarketId;

use super::super::earned_leverage::{wait, withdraw};
use super::super::levels::{levels, market, order};
use super::super::spreads::{Operator, price};
use super::super::sub_accounts::{factory, open, transfer};
use super::super::*;
use super::{accepted, id, levels_node_at};
use crate::clock::Clock;
use crate::micro_steps::witness::{MemberKind, Omitted, omit_each, replay};

const BTC: MarketId = 1;
const ETH: MarketId = 2;

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_every_unit_runs_from_a_pruned_padded_witness() {
    let genesis = crate::test_support::dev_config_with_binaries().genesis;
    let (mut node, genesis) = levels_node_at("witness-dev-scenario", genesis, ProtocolVersion::V112).await;
    let operator = Operator::serving(&node).await;

    println!("==> 1. an owner's family, a second wallet, trades, a resting limit and a bet under V112");
    let (owner, other) = (key(0xc1), key(0xc2));
    node.onboard(&owner).await;
    node.onboard(&other).await;
    let recorded = node.state.submit(Command::Admin(AdminCommand::SetSubAccountFactory(factory()))).await.unwrap();
    assert_eq!(recorded, [Event::AdminApplied]);
    price(&node, BTC, "100000").await;
    price(&node, ETH, "3000").await;
    for index in 0..2 {
        assert_eq!(open(&node, &owner, index).await.0, StatusCode::OK);
    }
    let first = factory().address(id(&owner), 0);
    assert_eq!(transfer(&node, &owner, id(&owner), first, "20000").await.0, StatusCode::OK);
    fill_for(&node, &owner, first, (BTC, Side::Buy, "0.1"), "100000").await;
    accepted(order(&node, &owner, BTC, Side::Sell, "0.05", market("100000"), levels(None, None)).await);
    accepted(order(&node, &other, BTC, Side::Buy, "0.2", market("100000"), levels(None, None)).await);
    accepted(order(&node, &owner, ETH, Side::Buy, "1", limit("2950"), levels(None, None)).await);
    let level = VolChange { underlying: BTC, level_bps: 4500 };
    assert_eq!(operator.send(&node, AdminCommand::SetBinaryVol(level)).await.unwrap()[0], Event::AdminApplied);
    bet(&node, &other).await;

    println!("==> 2. V113 activates, writing each account's count leaf one account a unit");
    let activated =
        node.state.submit(Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V113 })).await;
    assert_eq!(activated.unwrap(), [Event::AdminApplied]);

    println!("==> 3. the book trades on under V113");
    // A price each second gives BTC's index changes a markout spread.
    for step in 1..=5 {
        wait(&node, 1_000).await;
        price(&node, BTC, &format!("{}", 100_000 + step * 10)).await;
    }
    price(&node, BTC, "100000").await;
    fill_for(&node, &owner, first, (BTC, Side::Buy, "0.05"), "100000").await;
    wait(&node, HORIZON_MS as u64 + 1_000).await;
    price(&node, BTC, "100200").await;
    price(&node, ETH, "2940").await;
    bet(&node, &other).await;
    withdraw(&node, &owner, 1_000).await;
    wait(&node, HORIZON_MS as u64 + 1_000).await;
    price(&node, BTC, "100100").await;

    println!("==> 4. every unit after the activation runs from a pruned, padded witness to the whole replay's claim");
    let (mut proved, mut custody, mut activation) = (0, 0, 0);
    let commands = replay(&node.dir, |witnessed| {
        (proved, custody) = (proved + witnessed.proved, custody + witnessed.custody);
        activation += witnessed.activation;
    })
    .unwrap();
    println!(
        "{commands} commands, {proved} units from witnesses, {custody} custody and {activation} activation refused"
    );
    assert!(proved > 100, "{proved} units from witnesses");
    // The walk counts the owner, its funded sub-account and the second wallet, each in a unit of its own.
    assert!(activation >= 3, "{activation} activation units refused");

    println!(
        "==> 5. witnesses missing an owner, an order, a position, a nonce, a markout, a spread, a bet or a withdrawal"
    );
    let kinds: Vec<MemberKind> = vec![
        ("an owner", |path| matches!(path, [set, _] if set == "accounts")),
        ("an order", |path| matches!(path, [set, _, inner, _] if set == "accounts" && inner == "orders")),
        ("a position", |path| matches!(path, [set, _, inner, _] if set == "accounts" && inner == "positions")),
        ("a request nonce", |path| matches!(path, [set, _] if set == "request_nonces")),
        ("a markout", |path| matches!(path, [set, _] if set == "markouts")),
        ("a markout spread", |path| matches!(path, [set, _] if set == "markout_spreads")),
        ("a bet holding", |path| matches!(path, [set, _, inner, _] if set == "accounts" && inner == "binaries")),
        ("a queued withdrawal", |path| matches!(path, [set, _] if set == "withdrawal_queue")),
    ];
    let omitted = omit_each(&node.dir, &kinds).unwrap();
    for (kind, _) in &kinds {
        let Omitted { dropped, refused } = omitted.get(kind).copied().unwrap_or_default();
        println!("{kind}: {refused} of {dropped} witnesses missing it refused");
        assert!(dropped > 0 && refused > 0, "{kind}: {refused} of {dropped}");
    }

    println!("==> 6. the public log replays, and a restart recovers its root");
    let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: VAULT };
    let signer = AccountId(EnclaveKey::test_key().address());
    let mut replayed = replay_with_signer(&node.entries(), domain, signer).unwrap().engine;
    let policy = node.state.query(|engine| engine.access_policy().cloned()).await.unwrap();
    let (operator, clock, dir) = (node.state.operator, node.clock.clone(), node.dir.clone());
    let sequencer = node.tasks.remove(1);
    sequencer.abort();
    let _ = sequencer.await;
    // The log records the sub-account factory, which the restarted node's config names too.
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
    let mut recovered = Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), broadcast::channel(16).0, {
        mpsc::unbounded_channel().0
    })
    .unwrap();
    assert_eq!(recovered.state_root(), replayed.state_root());
    println!(
        "PASS: every unit after V113's activation walk runs from its witness, and witnesses missing a member are refused"
    );
}

/// A limit order at `price`.
fn limit(price: &str) -> OrderKind {
    OrderKind::Limit { price: price.parse().unwrap() }
}

/// `account`'s next request nonce.
async fn next_nonce(node: &Node, account: AccountId) -> u64 {
    node.state.query(move |engine| engine.next_request_nonce(account)).await.unwrap()
}

/// `owner`'s market order for its account `account`, on that account's nonce, which must fill.
async fn fill_for(
    node: &Node,
    owner: &SigningKey,
    account: AccountId,
    (market_id, side, qty): (MarketId, Side, &str),
    quoted: &str,
) {
    let (nonce, expires_at) = (next_nonce(node, account).await, node.clock.now_ms() + 60_000);
    let mut request = OrderRequest {
        account,
        client_id: nonce,
        market: market_id,
        side,
        qty: qty.parse().unwrap(),
        kind: market(quoted),
        reduce_only: false,
        take_profit: None,
        stop_loss: None,
        trail_bps: None,
        guaranteed_stop: false,
        auth: None,
    };
    let hash = eip712::order_hash(&eip712::domain(31_337, VAULT), &request, nonce, expires_at);
    request.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(owner, &hash), pq: None });
    let events = accepted(node.post("/v1/orders", json!(request)).await);
    assert!(events.as_array().unwrap().iter().any(|event| event["type"] == "fill"), "{events}");
}

/// `client` buys ten yes contracts of the BTC daily strike nearest the index, at its ask.
async fn bet(node: &Node, client: &SigningKey) {
    let view = node.get("/v1/binaries").await;
    let btc = view["underlyings"].as_array().unwrap().iter().find(|u| u["market"] == BTC).unwrap();
    let daily = btc["expiries"].as_array().unwrap().iter().find(|e| e["kind"] == "daily").unwrap();
    let strikes = daily["strikes"].as_array().unwrap();
    let near = |strike: &&Value| {
        (strike["strike"].as_str().unwrap().parse::<Fixed>().unwrap() - Fixed::from_int(100_000)).abs()
    };
    let strike = strikes.iter().min_by_key(near).unwrap();
    let market_id = strike["market"].as_u64().unwrap() as MarketId;
    let ask = strike["yes"]["ask"].as_str().unwrap();
    let events = accepted(order(node, client, market_id, Side::Buy, "10", market(ask), levels(None, None)).await);
    assert!(events.as_array().unwrap().iter().any(|event| event["type"] == "binary_filled"), "{events}");
}
