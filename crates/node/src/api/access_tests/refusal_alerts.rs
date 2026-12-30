//! Tests the Warning `api_refusal_allowance_full`, in protocol version `V123` and later. The API raises it once a
//! minute while the part of the refusal allowance that accounts share turns compact records away. One account past
//! only its own share raises nothing.

use engine_core::request_limits::{REFUSALS_PER_ACCOUNT, UNCREDITED_REFUSALS};

use super::*;
use crate::trusted_time::tests::logs::Logs;

/// Returns the keys of `count` accounts that were never credited, from `first` on.
fn strangers(first: u8, count: u64) -> Vec<SigningKey> {
    (0..u8::try_from(count).unwrap()).map(|offset| key(first + offset)).collect()
}

#[tokio::test]
async fn one_accounts_share_raises_nothing_and_the_shared_part_raises_one_warning() {
    let (logs, _guard) = Logs::capture();
    let node = Node::start("refusal-alerts", true).await;
    let alerts = || logs.warnings("api_refusal_allowance_full");

    // A credited account's records of an order on a nonce ahead of the next spend its own share. They leave room in the
    // part of the allowance that accounts share.
    let client = key(0xa9);
    node.onboard(&client).await;
    for _ in 0..REFUSALS_PER_ACCOUNT.burst {
        assert_eq!(node.post("/v1/orders", order(&client, 5)).await.0, StatusCode::CONFLICT);
    }
    assert_eq!(node.post("/v1/orders", order(&client, 5)).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(alerts(), 0, "one account's share is its own problem");

    // Records from accounts never credited spend the part of the allowance that such accounts share.
    for stranger in strangers(0x10, UNCREDITED_REFUSALS.burst) {
        assert_eq!(node.post("/v1/orders", order(&stranger, 0)).await.0, StatusCode::FORBIDDEN);
    }
    // The API turns the next records away with nothing logged, and the operator hears of it once.
    let logged = node.commands();
    for stranger in strangers(0x60, 3) {
        assert_eq!(node.post("/v1/orders", order(&stranger, 0)).await.0, StatusCode::TOO_MANY_REQUESTS);
    }
    assert_eq!(node.commands(), logged);
    assert_eq!(alerts(), 1, "the alert is raised once a minute");
}

#[tokio::test]
async fn a_record_that_the_sequencer_turns_away_for_the_shared_part_raises_the_warning() {
    let (logs, _guard) = Logs::capture();
    let node = Node::start("refusal-alerts-race", true).await;
    // One token of the part that never-credited accounts share is left.
    for stranger in strangers(0x10, UNCREDITED_REFUSALS.burst - 1) {
        assert_eq!(node.post("/v1/orders", order(&stranger, 0)).await.0, StatusCode::FORBIDDEN);
    }
    // Two records arrive at once. The API reads the engine for both before the sequencer logs either, so the
    // sequencer logs the first and turns the second away.
    let (first, second) = (key(0x60), key(0x61));
    let logged = node.commands();
    let (a, b) = tokio::join!(node.post("/v1/orders", order(&first, 0)), node.post("/v1/orders", order(&second, 0)));
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::FORBIDDEN, StatusCode::TOO_MANY_REQUESTS], "{a:?} {b:?}");
    assert_eq!(node.commands(), logged + 1);
    assert_eq!(logs.count("a compact refusal past the refusal allowance; nothing logged"), 1, "the sequencer's");
    assert_eq!(logs.warnings("api_refusal_allowance_full"), 1);
}

#[tokio::test]
async fn a_record_that_the_sequencer_turns_away_for_its_accounts_share_raises_nothing() {
    let (logs, _guard) = Logs::capture();
    let node = Node::start("refusal-alerts-own-race", true).await;
    let client = key(0xaa);
    node.onboard(&client).await;
    // One token of the account's own share is left, and the shared part has room.
    for _ in 1..REFUSALS_PER_ACCOUNT.burst {
        assert_eq!(node.post("/v1/orders", order(&client, 5)).await.0, StatusCode::CONFLICT);
    }
    // Two records arrive at once. The sequencer logs the first and turns the second away for the account's share.
    let logged = node.commands();
    let (a, b) = tokio::join!(node.post("/v1/orders", order(&client, 5)), node.post("/v1/orders", order(&client, 6)));
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CONFLICT, StatusCode::TOO_MANY_REQUESTS], "{a:?} {b:?}");
    assert_eq!(node.commands(), logged + 1);
    assert_eq!(logs.count("a compact refusal past the refusal allowance; nothing logged"), 1, "the sequencer's");
    assert_eq!(logs.warnings("api_refusal_allowance_full"), 0, "one account's share is its own problem");
}
