//! The replay dispute scenario's take-over: a member opens a reserved defence and its process stops, and the next
//! member that holds the key takes the defence over once its move has waited half a move's time.

use std::sync::Arc;

use alloy::primitives::{Address, U256};
use serde_json::json;
use tokio::time::timeout;

use super::super::chain::Chain;
use super::super::chain::dispute::{Deployed, MOVE_SECS};
use super::super::node::Node;
use super::liar::Liar;
use super::{LEG_WAIT, NodeDefender, balanceOfCall, game_state, players};
use crate::config::CustodySection;
use crate::custody::StandbyReader;
use crate::dispute::contract::SLOTS;
use crate::dispute::play::Deployment;
use crate::standby_key::chain::StandbyChain;
use crate::tee::EnclaveKey;

/// The relayer of the member that holds the key next: an account Anvil sends from for the scenario, with ether for gas.
pub(super) async fn successor_relayer(chain: &Chain) -> Address {
    let relayer = Address::repeat_byte(0x5c);
    chain.rpc("anvil_impersonateAccount", json!([format!("{relayer:#x}")])).await;
    chain.rpc("anvil_setBalance", json!([format!("{relayer:#x}"), "0x56bc75e2d63100000"])).await;
    relayer
}

/// Opens challenge `id`'s reserved defence from `relayer` under `key`, then stops that member's defender, as its
/// process stops, and lets half the move's time pass with the defence's move unmade. Returns the defender of the
/// member that holds the key next, from `successor`, which takes the defence over at its first poll, with the slot
/// holding its key.
pub(super) async fn stop_the_opener(
    chain: &Chain,
    dispute: Deployed,
    (node, key, custody): (&Node, &Arc<EnclaveKey>, &CustodySection),
    (deployment, relayer, successor): (Deployment, Address, Address),
    (liar, reader): (&Liar, &StandbyReader),
    id: u64,
) -> (NodeDefender, players::KeySlot) {
    let game = id * SLOTS;
    let (mut opener, _key) = players::defender(chain, (node, key, custody), (deployment, relayer), false);
    let opened = async {
        while game_state(chain, dispute, game).await.defender != relayer {
            opener.poll().await.unwrap_or_else(|e| println!("    the opener's poll failed: {e:#}"));
            chain.mine_at(chain.latest_timestamp().await + 1).await;
        }
    };
    timeout(LEG_WAIT, opened).await.expect("the opener opens the reserved defence");
    // Its process stops: dropping the defender ends its tasks, a play in flight included.
    drop(opener);
    println!("    the member that opened the reserved defence stopped");
    // A first round it posted before it stopped is answered, so the defender's move is the one left unmade.
    let answered = async {
        while game_state(chain, dispute, game).await.challengerToMove {
            let block = reader.latest().await.expect("an agreed block");
            liar.play(&block, game).await.unwrap_or_else(|e| panic!("the liar's answer: {e:#}"));
            chain.mine_at(chain.latest_timestamp().await + 1).await;
        }
    };
    timeout(LEG_WAIT, answered).await.expect("the liar answers");
    let due = game_state(chain, dispute, game).await.due;
    chain.mine_at(due - MOVE_SECS / 2).await;
    let state = game_state(chain, dispute, game).await;
    assert_eq!((state.defender, state.challengerToMove), (relayer, false), "the opener's move, unmade");
    assert!(state.due > chain.latest_timestamp().await, "and still due");
    let balance = chain.view(chain.usdc, balanceOfCall { account: successor }).await;
    assert_eq!(balance, U256::ZERO, "the reserved defence needs no bond from the successor");
    players::defender(chain, (node, key, custody), (deployment, successor), true)
}
