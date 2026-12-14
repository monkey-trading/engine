//! The admin route's checks against what the contracts hold: an emission schedule's period budget and start
//! against the minter's, and a staking config's epoch and cooldown against the staking contract's. A refused
//! command stays out of the log.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use engine_core::Fixed;
use engine_core::emissions::{EmissionSchedule, TokenUnits};
use engine_core::staking::StakingConfig;

use super::*;
use crate::custody::StakingTerms;

#[tokio::test]
async fn an_emission_schedule_must_have_the_minters_period_budget_and_start() {
    let mut node = Node::start("emission-schedule").await;
    node.state.minter_schedule = Some(EmissionSchedule { start_ms: NOW, period_budget: TokenUnits(1_000) });
    let init = |start_ms, budget| {
        AdminCommand::InitEmissions(EmissionSchedule { start_ms, period_budget: TokenUnits(budget) })
    };
    let refused = [
        (init(NOW, 1_001), "1001 differs from the minter's 1000".to_owned()),
        (init(NOW + 1, 1_000), format!("start {} ms differs from the minter's {NOW} ms", NOW + 1)),
        (init(NOW + 600_000, 1_000), format!("start {} ms differs from the minter's {NOW} ms", NOW + 600_000)),
    ];
    for (command, reason) in refused {
        let (status, body) =
            node.post("/v1/admin", serde_json::to_value(node.sign(0, command, NOW + 60_000)).unwrap()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.to_string().contains(&reason), "{body}");
    }
    assert!(admin_entries(&node.entries()).is_empty(), "a refused schedule stays out of the log");

    let (status, events) =
        node.post("/v1/admin", serde_json::to_value(node.sign(0, init(NOW, 1_000), NOW + 60_000)).unwrap()).await;
    assert_eq!((status, events), (StatusCode::OK, serde_json::json!([{ "type": "admin_applied" }])));
}

/// The contract's epoch and cooldown, in seconds, as the decided launch values.
const CONTRACT: (u64, u64) = (86_400, 2_419_200);

fn init_staking(epoch_ms: Millis, cooldown_ms: Millis) -> AdminCommand {
    let liquidity_floor = Fixed::from_int(30_500_000);
    AdminCommand::InitStaking(StakingConfig { liquidity_floor, epoch_ms, start_ms: NOW, cooldown_ms })
}

#[tokio::test]
async fn a_staking_config_must_have_the_epoch_and_cooldown_the_staking_contract_holds() {
    let mut node = Node::start_on("staking-terms", true).await;
    let reads = Arc::new(AtomicUsize::new(0));
    node.state.staking_terms = Some(StakingTerms::counting(Some(CONTRACT), reads.clone()));
    for (command, wrong) in [
        (init_staking(1_800_000, 2_419_200_000), "epoch 1800000 ms differs from the staking contract's 86400 s"),
        (init_staking(86_400_000, 86_400_000), "cooldown 86400000 ms differs from the staking contract's 2419200 s"),
    ] {
        let (status, body) = send(&node, 0, command).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.to_string().contains(wrong), "{body}");
        assert!(admin_entries(&node.entries()).is_empty(), "a refused config stays out of the log");
    }

    let (status, events) = send(&node, 0, init_staking(86_400_000, 2_419_200_000)).await;
    assert_eq!((status, events), (StatusCode::OK, serde_json::json!([{ "type": "admin_applied" }])));
    assert_eq!(reads.load(Ordering::SeqCst), 3, "each fresh request read the contract once");

    // The same signed request again, and one that has expired, are refused before any read of the chain.
    let (status, body) = send(&node, 0, init_staking(86_400_000, 2_419_200_000)).await;
    assert_ne!(status, StatusCode::OK, "{body}");
    let expired = node.sign(1, init_staking(86_400_000, 2_419_200_000), NOW - 1);
    let (status, body) = node.post("/v1/admin", serde_json::to_value(expired).unwrap()).await;
    assert_ne!(status, StatusCode::OK, "{body}");
    assert_eq!(reads.load(Ordering::SeqCst), 3, "a replayed or expired request costs the providers nothing");
}

#[tokio::test]
async fn a_staking_config_waits_while_the_staking_contract_cannot_be_read() {
    let mut node = Node::start_on("staking-terms-unread", true).await;
    node.state.staking_terms = Some(StakingTerms::fixed(None));
    let body = serde_json::to_value(node.sign(0, init_staking(86_400_000, 2_419_200_000), NOW + 60_000)).unwrap();
    let (status, body) = node.post("/v1/admin", body).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(admin_entries(&node.entries()).is_empty(), "nothing is sequenced on a contract nobody could read");
}

/// `command` posted to the admin route, signed with the operator's `nonce`.
pub(super) async fn send(node: &Node, nonce: u64, command: AdminCommand) -> (StatusCode, Value) {
    node.post("/v1/admin", serde_json::to_value(node.sign(nonce, command, NOW + 60_000)).unwrap()).await
}
