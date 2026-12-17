//! The `V112` dev scenario: the pre-open window on a dev node, through the signed order, cancel and levels routes,
//! the market, account and notice reads, on deterministic time. WTI reopens after the weekend and US500 after its
//! daily break: each enters its window five minutes before its open, takes orders in it and fills none, and at the
//! open takes its first price as its one reopening price, at which the orders waiting and the stops and limits it
//! triggers fill, the triggered closes first, then a close-out at the same price. Then the node resumes from its log
//! cut back to a checkpoint, as a takeover's start cuts it, through the rollback kept beside the log: the rollback is
//! served with the notice, a resting order cancelled in the span rolled back is on the book again, the client cancels
//! it and raises a stop loss in the window while the market reads shut, and nothing fills before the reopening price,
//! where the stop loss closes first. The public log replays to the same state, which a restart recovers.

use engine_core::event::Fill;
use engine_core::pre_open::Rollback;
use engine_core::types::MarketId;

use super::levels::{levels, market, order, set_levels};
use super::levels_scenario::{accepted, fixed, id, levels_node, listed, read, restart};
use super::spreads::price;
use super::*;
use crate::checkpoints::Takeover;
use crate::clock::Clock;
use crate::config::Genesis;

const BTC: MarketId = 1;
const US500: MarketId = 20;
const WTI: MarketId = 32;
/// Sunday 25 October 2026, 17:00 in Chicago: WTI's reopening after the weekend.
const WTI_OPEN: i64 = 1_792_965_600_000;
/// Monday 26 October 2026, 18:00 in New York: US500's reopening after its daily break.
const US500_OPEN: i64 = 1_793_052_000_000;
/// The windows: 5 minutes ending at each open, 30 minutes after a rollback.
const SESSION_MS: i64 = 300_000;
const ROLLBACK_MS: i64 = 1_800_000;

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_markets_reopen_through_their_pre_open_windows_at_one_price() {
    let (mut node, genesis) = levels_node("pre-open-dev-scenario").await;
    let (a, b, c) = (key(0x91), key(0x92), key(0x93));
    for client in [&a, &b, &c] {
        node.onboard(client).await;
    }

    // 1. Mid-week WTI trades at 70: A holds 1,000 long with a stop loss at 68.5, C holds 13,000 long, which a
    // reopening below about 62.6 takes under its close-out level, and B rests a buy limit at 69.
    price(&node, WTI, "70").await;
    accepted(order(&node, &a, WTI, Side::Buy, "1000", market("70"), levels(None, Some("68.5"))).await);
    accepted(order(&node, &c, WTI, Side::Buy, "13000", market("70"), levels(None, None)).await);
    let limit = order_id(&accepted(order(&node, &b, WTI, Side::Buy, "100", limit_at("69"), none()).await));

    // 2. Five minutes before Sunday's open WTI enters its window: the market read names its end, and B's market
    // buy waits, a resting order of its own kind.
    wait_until(&node, WTI_OPEN - SESSION_MS).await;
    let wti = listed(&node, WTI).await;
    let entered = wti["pre_open"]["from"].as_i64().unwrap();
    assert!((WTI_OPEN - SESSION_MS..WTI_OPEN).contains(&entered), "{wti}");
    assert_eq!((&wti["open"], &wti["pre_open"]["until"]), (&json!(false), &json!(WTI_OPEN)), "{wti}");
    wait_until(&node, WTI_OPEN - 120_000).await;
    let events = accepted(order(&node, &b, WTI, Side::Buy, "50", market("70"), none()).await);
    assert!(fills_in(&events).is_empty(), "{events}");
    let waiting = order_id(&events);
    assert_eq!(read(&node, &b).await["orders"][waiting.to_string()]["kind"]["kind"], "market");

    // 3. At the open the first price, 62, reopens WTI: A's stop loss closes first, then B's limit and B's market
    // buy in order id order, each at index 62, then C is closed out at the same price.
    wait_until(&node, WTI_OPEN).await;
    let events = price(&node, WTI, "62").await;
    assert!(events.contains(&Event::MarketReopened { market: WTI, index: fixed("62") }), "{events:?}");
    let fills: Vec<_> = fills_of(&events).iter().map(|fill| (fill.account, fill.liquidation, fill.index)).collect();
    let at = fixed("62");
    let expected = [(id(&a), false, at), (id(&b), false, at), (id(&b), false, at), (id(&c), true, at)];
    assert_eq!(fills, expected, "{events:?}");
    assert_eq!((fills_of(&events)[1].order_id, fills_of(&events)[2].order_id), (limit, waiting));
    let wti = listed(&node, WTI).await;
    assert_eq!((&wti["open"], wti.get("pre_open")), (&json!(true), None), "{wti}");

    // 4. US500 across Monday's daily break: A rests a sell stop at 5,990 before it, B's market buy waits in the
    // window, and the first price after the open, 5,980, fills both at that index, the stop first by order id.
    wait_until(&node, US500_OPEN - 3 * 3_600_000).await;
    price(&node, US500, "6000").await;
    let stop = order_id(&accepted(order(&node, &a, US500, Side::Sell, "10", stop_at("5990"), none()).await));
    wait_until(&node, US500_OPEN - 60_000).await;
    assert_eq!(listed(&node, US500).await["pre_open"]["until"], json!(US500_OPEN));
    let waiting = order_id(&accepted(order(&node, &b, US500, Side::Buy, "5", market("6000"), none()).await));
    wait_until(&node, US500_OPEN).await;
    let events = price(&node, US500, "5980").await;
    let filled: Vec<_> = fills_of(&events).iter().map(|fill| (fill.order_id, fill.index)).collect();
    assert_eq!(filled, [(stop, fixed("5980")), (waiting, fixed("5980"))], "{events:?}");

    // 5. A holds a BTC long with a stop loss at 90,000 and rests a buy limit, which a checkpoint covers, then
    // cancels the limit.
    price(&node, BTC, "100000").await;
    accepted(order(&node, &a, BTC, Side::Buy, "0.1", market("100000"), levels(None, Some("90000"))).await);
    let back = order_id(&accepted(order(&node, &a, BTC, Side::Buy, "0.1", limit_at("95000"), none()).await));
    let checkpoint = checkpoint_after(&node).await;
    accepted(cancel(&node, &a, back).await);
    node.move_time(1_000).await;

    // 6. The node resumes from its log cut back to that checkpoint, as a takeover's start cuts it: the rollback is
    // served with the notice, every market is in its window, and A's limit is on the book again.
    let rollback = resume_from(&mut node, &genesis, &checkpoint).await;
    let resumed = node.state.query(Engine::now).await.unwrap();
    let notice = node.get("/v1/notice").await;
    let record = json!({
        "checkpoint_seq": checkpoint.seq,
        "checkpoint_root": checkpoint.root,
        "from_ms": rollback.from_ms,
        "to_ms": rollback.to_ms,
        "resumed_at_ms": resumed,
    });
    assert_eq!(notice["rollback"], record, "{notice}");
    assert_eq!(listed(&node, BTC).await["pre_open"], json!({ "from": resumed, "until": resumed + ROLLBACK_MS }));
    assert!(read(&node, &a).await["orders"].get(back.to_string()).is_some(), "the cancel was rolled back");

    // 7. In the window BTC trades through the limit and nothing fills or is marked; A cancels the limit again and
    // raises its stop loss to 95,000 through the levels route, measured from the last mark, and B's market buy
    // waits. At the window's end BTC reopens at 94,000: A's stop loss closes first, then B's buy fills, each at that
    // index.
    wait_until(&node, resumed + 60_000).await;
    let events = price(&node, BTC, "94000").await;
    assert!(fills_of(&events).is_empty(), "{events:?}");
    assert_eq!(listed(&node, BTC).await["open"], json!(false));
    let events = accepted(cancel(&node, &a, back).await);
    assert_eq!(events[0]["type"], "order_cancelled", "{events}");
    accepted(set_levels(&node, &a, &a, BTC, levels(None, Some("95000"))).await);
    assert_eq!(read(&node, &a).await["levels"][BTC.to_string()]["stop_loss"], json!("95000"));
    let waiting = order_id(&accepted(order(&node, &b, BTC, Side::Buy, "0.1", market("100000"), none()).await));
    wait_until(&node, resumed + ROLLBACK_MS).await;
    let events = price(&node, BTC, "94000").await;
    assert!(events.contains(&Event::MarketReopened { market: BTC, index: fixed("94000") }), "{events:?}");
    let filled: Vec<_> = fills_of(&events).iter().map(|fill| (fill.account, fill.index)).collect();
    assert_eq!(filled, [(id(&a), fixed("94000")), (id(&b), fixed("94000"))], "{events:?}");
    assert_eq!(fills_of(&events)[1].order_id, waiting);

    // 8. The public log, from its genesis through the cut and the resumption, replays against the enclave's key to
    // the same state, and a restart recovers the root it replays to.
    let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: VAULT };
    let signer = AccountId(EnclaveKey::test_key().address());
    let mut replayed = replay_with_signer(&node.entries(), domain, signer).unwrap().engine;
    let accounts = [id(&a), id(&b), id(&c)];
    let live = node.state.query(move |engine| accounts.map(|id| engine.accounts()[&id].clone())).await.unwrap();
    assert_eq!(accounts.map(|id| replayed.accounts()[&id].clone()), live);
    assert_eq!(replayed.rollback().map(|record| record.checkpoint_seq), Some(checkpoint.seq));
    assert_eq!(restart(&mut node, &genesis).await, replayed.state_root());
}

/// Stops `node`'s sequencer, cuts its log back to `checkpoint` as a takeover's start does, keeping the rollback
/// beside the log first, and serves its API from a sequencer recovered from what is left, which sequences the
/// rollback kept first; the rollback.
async fn resume_from(node: &mut Node, genesis: &Genesis, checkpoint: &crate::log::Checkpoint) -> Rollback {
    let policy = node.state.query(|engine| engine.access_policy().cloned()).await.unwrap();
    let sequencer = node.tasks.remove(1);
    sequencer.abort();
    let _ = sequencer.await;
    let signer = AccountId(EnclaveKey::test_key().address());
    let to = Takeover { seq: checkpoint.seq, root: checkpoint.root.clone(), signer };
    crate::standby::keep_rollback(&node.dir, &to).unwrap();
    crate::standby::cut_marked(&node.dir, &to).unwrap();
    node.clock.advance(Duration::from_millis(60_000));
    let (published, manifest) = watch::channel(Manifest::default());
    let cfg = crate::sequencer::SequencerConfig {
        access_policy: policy,
        chain_id: 31_337,
        vault: VAULT,
        operator: node.state.operator,
        clock: node.clock.clone(),
        genesis: crate::sequencer::genesis_commands(genesis),
        ..sequencer_config(&node.dir, published)
    };
    let enclave = Arc::new(EnclaveKey::test_key());
    let mut recovered =
        Sequencer::recover(cfg, enclave, node.state.stream.clone(), mpsc::unbounded_channel().0).unwrap();
    recovered.trust(sample_around(node.clock.as_ref())).unwrap();
    let rollback = crate::standby::pending_rollback(&node.dir).unwrap().expect("the rollback kept beside the log");
    recovered.resume_kept_rollback(&node.dir, rollback.clone()).unwrap();
    let (tx, rx) = mpsc::channel(64);
    node.tasks.push(tokio::spawn(async move { recovered.run(rx).await.unwrap() }));
    (node.state.tx, node.state.manifest) = (tx, manifest);
    node.app = router(node.state.clone()).layer(Extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9)))));
    node.source.lock().unwrap().observed_at = node.clock.now_ms();
    rollback
}

/// The first checkpoint the log holds after its last command now, once the sequencer writes one.
async fn checkpoint_after(node: &Node) -> crate::log::Checkpoint {
    let last = node.state.query(Engine::last_seq).await.unwrap().expect("commands");
    loop {
        let found = node.entries().into_iter().find_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) if checkpoint.seq >= last => Some(checkpoint),
            _ => None,
        });
        if let Some(checkpoint) = found {
            return checkpoint;
        }
        node.move_time(1).await;
    }
}

/// `client`'s signed cancel of `order_id` through the cancel route: its status and events.
async fn cancel(node: &Node, client: &SigningKey, order_id: u64) -> (StatusCode, Value) {
    let account = id(client);
    let nonce = node.state.query(move |engine| engine.next_request_nonce(account)).await.unwrap();
    let expires_at = node.clock.now_ms() + 60_000;
    let hash = eip712::cancel_hash(&eip712::domain(31_337, VAULT), account, order_id, nonce, expires_at);
    let auth = RequestAuth { nonce, expires_at, signature: eip712::sign(client, &hash), pq: None };
    let request = engine_core::command::CancelRequest { account, order_id, auth: Some(auth) };
    node.post("/v1/orders/cancel", json!(request)).await
}

/// Moves the node's time forward to `at`, with the screening source observing at it.
async fn wait_until(node: &Node, at: i64) {
    let ms = at - node.clock.now_ms();
    node.move_time(u64::try_from(ms).expect("time moves forward")).await;
    node.source.lock().unwrap().observed_at = node.clock.now_ms();
}

/// No levels.
fn none() -> engine_core::levels::PositionLevels {
    levels(None, None)
}

/// A limit order's kind at `price`.
fn limit_at(price: &str) -> OrderKind {
    OrderKind::Limit { price: fixed(price) }
}

/// A stop order's kind at `price`.
fn stop_at(price: &str) -> OrderKind {
    OrderKind::Stop { price: fixed(price) }
}

/// The order id the one `order_accepted` in `events` names.
fn order_id(events: &Value) -> u64 {
    let accepted: Vec<_> =
        events.as_array().unwrap().iter().filter(|event| event["type"] == "order_accepted").collect();
    let [event] = accepted[..] else { panic!("one order accepted: {events}") };
    event["order_id"].as_u64().unwrap()
}

/// The fills in an answer's events.
fn fills_in(events: &Value) -> Vec<&Value> {
    events.as_array().unwrap().iter().filter(|event| event["type"] == "fill").collect()
}

/// The fills in `events`, in order.
fn fills_of(events: &[Event]) -> Vec<&Fill> {
    events.iter().filter_map(|event| if let Event::Fill(fill) = event { Some(fill) } else { None }).collect()
}
