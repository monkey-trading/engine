//! The `V106` dev scenario: a tier's margin discount raises the leverage a wallet opens at, through the signed
//! order route and the account read on deterministic time. The node's tier table is dev's, whose fixture names
//! discounts of 10%, 20% and 30% at tiers 1 to 3, with thresholds a few fills reach in a day ($100k counted for tier
//! 1, $300k for tier 2, $550k for tier 3). A fresh wallet holding $10,000 shorts $198k of BTC-USD at the market's own
//! 1% band; at tier 1 the same short needs 0.9% and an order is refused at 0.9% of the position it would make, at
//! tier 2 at 0.8% and at tier 3 at 0.7%, while its close-out level stays BTC's 1% at 50%: BTC rising closes the short
//! out where its equity falls below that, not below 0.7% of it. The public log replays to the same state, and a
//! restart recovers it.

use engine_core::types::MarketId;
use engine_core::volume_tier::MIN_HOLD_MS;

use super::earned_leverage::{wait, withdraw};
use super::spreads::{fill_event, order_events, price};
use super::*;

const BTC: MarketId = 1;

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_a_tiers_margin_discount_raises_leverage_and_not_the_close_out_level() {
    let mut genesis = crate::test_support::dev_config_with_fixtures().genesis;
    let tiers = [0, 100_000, 300_000, 550_000];
    for (tier, threshold) in genesis.params.volume_tiers.iter_mut().zip(tiers) {
        (tier.threshold, tier.day_divisor) = (Fixed::from_int(threshold), 1);
    }
    let discounts: Vec<i64> = genesis.params.volume_tiers.iter().map(|tier| tier.margin_discount_bps).collect();
    assert_eq!(discounts, [0, 1_000, 2_000, 3_000], "dev's fixture");
    let mut node =
        Node::start_from("margin-discount-dev-scenario", true, true, false, &genesis, ProtocolVersion::LATEST).await;
    let a = key(0x84);
    let wallet = eip712::address(a.verifying_key());
    node.onboard(&a).await;
    let events = withdraw(&node, &a, 90_000).await;
    assert!(events.as_array().unwrap().iter().any(|event| event["type"] == "withdrawal_queued"), "{events}");

    // 1. A fresh wallet holding $10,000 opens a $198k short at tier 0: BTC's 1% band, 100x.
    price(&node, BTC, "100000").await;
    fill_event(&node, &a, BTC, Side::Sell, "1.98", "100000").await;
    let read = standing(&node, wallet).await;
    assert_eq!(read, (0, "1980".into(), json!("100"), "990".into()), "tier 0");

    // 2. Held 60 s, it reaches tier 1: the same short needs 0.9%, $1,782, and the account opens at 111x. $10
    // more BTC would make $1.198M and need $10,782, which it does not hold.
    wait(&node, MIN_HOLD_MS as u64).await;
    price(&node, BTC, "100000").await;
    assert_eq!(standing(&node, wallet).await, (1, "1782".into(), json!("111.111111111"), "990".into()));
    assert_eq!(refused_at(&node, &a, "10").await, "10782");
    fill_event(&node, &a, BTC, Side::Sell, "2.02", "100000").await;

    // 3. At $400k, tier 2's 0.8%: $3,200 and 125x, the close-out level the market's 1% at 50% of $400k.
    wait(&node, MIN_HOLD_MS as u64).await;
    price(&node, BTC, "100000").await;
    assert_eq!(standing(&node, wallet).await, (2, "3200".into(), json!("125"), "2000".into()));
    assert_eq!(refused_at(&node, &a, "10").await, "11200");
    fill_event(&node, &a, BTC, Side::Sell, "2", "100000").await;

    // 4. At $600k, tier 3's 0.7%: $4,200 and about 143x.
    wait(&node, MIN_HOLD_MS as u64).await;
    price(&node, BTC, "100000").await;
    assert_eq!(standing(&node, wallet).await, (3, "4200".into(), json!("142.857142857"), "3000".into()));
    assert_eq!(refused_at(&node, &a, "10").await, "11200");

    // 5. BTC rising to $101,000 leaves the short open, its equity above half of the market's 1%; at $101,200 its
    // equity is below that though above half of tier 3's 0.7%, and the short is closed out.
    wait(&node, 1_000).await;
    let events = price(&node, BTC, "101000").await;
    assert!(!events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
    wait(&node, 1_000).await;
    let events = price(&node, BTC, "101200").await;
    let closed =
        events.iter().any(|event| matches!(event, Event::Fill(fill) if fill.liquidation && fill.account == wallet));
    assert!(closed, "{events:?}");

    // 6. The public log, the signed withdrawals included, replays against the enclave's key to the same
    // state, and a restart recovers the root it replays to.
    let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: VAULT };
    let signer = AccountId(EnclaveKey::test_key().address());
    let mut replayed = replay_with_signer(&node.entries(), domain, signer).unwrap().engine;
    let live =
        node.state.query(move |engine| (engine.accounts()[&wallet].clone(), engine.margin_standing(wallet))).await;
    assert_eq!(live.unwrap(), (replayed.accounts()[&wallet].clone(), replayed.margin_standing(wallet)));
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
        ..sequencer_config(&dir, watch::channel(Manifest::default()).0)
    };
    let enclave = Arc::new(EnclaveKey::test_key());
    let mut recovered =
        Sequencer::recover(cfg, enclave, broadcast::channel(16).0, mpsc::unbounded_channel().0).unwrap();
    assert_eq!(recovered.state_root(), replayed.state_root());
}

/// `account`'s volume tier, initial requirement, BTC's maximum leverage and maintenance requirement, from the
/// account read.
async fn standing(node: &Node, account: AccountId) -> (u64, String, Value, String) {
    let read = node.get(&format!("/v1/accounts/{account}")).await;
    let text = |key: &str| read[key].as_str().unwrap().to_owned();
    (
        read["volume"]["tier"].as_u64().unwrap(),
        text("initial_margin"),
        read["max_leverage"][BTC.to_string()].clone(),
        text("maintenance_margin"),
    )
}

/// The initial requirement `client`'s BTC short of `qty` at $100,000 is refused below.
async fn refused_at(node: &Node, client: &SigningKey, qty: &str) -> String {
    let events = order_events(node, client, BTC, Side::Sell, qty, "100000").await;
    let refused = events.as_array().unwrap().iter().find(|event| event["type"] == "order_rejected");
    let reason = &refused.unwrap_or_else(|| panic!("{events}"))["reason"];
    assert_eq!(reason["kind"], "insufficient_margin", "{events}");
    reason["required"].as_str().unwrap().to_owned()
}
