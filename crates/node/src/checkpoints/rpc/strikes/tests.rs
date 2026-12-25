//! The strikes and the retired signer read through a JSON-RPC stand-in, as a provider answers them.

use alloy::primitives::{Address, B256, Bytes, LogData};
use alloy::sol_types::SolValue;
use axum::extract::State;
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};

use super::*;
use crate::config::{CheckpointSection, FinalityTag};
use crate::log::CheckpointDomain;

const VAULT: [u8; 20] = [0x7a; 20];
const STRUCK: Address = Address::repeat_byte(0x22);
const RETIRED: Address = Address::repeat_byte(0x33);
const CURRENT: Address = Address::repeat_byte(0x44);

/// One `CheckpointsStruck` log of the vault's store, in block 90 at index 3.
fn struck_log() -> Value {
    let event = CheckpointsStruck {
        epoch: 2,
        by: Address::repeat_byte(0xfa),
        signer: STRUCK,
        firstSeq: 40,
        refused: 2,
        hasCheckpoint: true,
        latestSeq: 30,
        retired: RETIRED,
    };
    let data: LogData = event.encode_log_data();
    let inner = alloy::primitives::Log { address: crate::checkpoints::store::address(AccountId(VAULT)), data };
    let log = Log {
        inner,
        block_hash: Some(B256::repeat_byte(0x90)),
        block_number: Some(90),
        block_timestamp: None,
        transaction_hash: Some(B256::repeat_byte(0xab)),
        transaction_index: Some(0),
        log_index: Some(3),
        removed: false,
    };
    serde_json::to_value(log).unwrap()
}

/// What the stand-in vault records: its signer epoch in force and signer now, the epoch its store records struck, and
/// the epoch whose signer a strike retired (`struckEpoch`).
#[derive(Clone, Copy)]
struct Recorded {
    in_force: u64,
    current: Address,
    struck: u64,
    retired: u64,
}

/// A provider at block 100 holding the log, whose vault records what `recorded` names; every epoch's signer is
/// `STRUCK`.
async fn answer(State(recorded): State<Recorded>, Json(request): Json<Value>) -> Json<Value> {
    let result = match request["method"].as_str().unwrap() {
        "eth_blockNumber" => json!("0x64"),
        "eth_getLogs" => {
            let filter = &request["params"][0];
            assert_eq!(filter["fromBlock"], "0x5a", "{filter}");
            json!([struck_log()])
        }
        "eth_call" => {
            assert_eq!(request["params"][1], "0x64", "every read at the latest block");
            let input: Bytes = serde_json::from_value(request["params"][0]["input"].clone()).unwrap();
            let answer = match &input[..4] {
                selector if selector == struckEpochCall::SELECTOR => recorded.retired.abi_encode(),
                selector if selector == signerEpochCall::SELECTOR => recorded.in_force.abi_encode(),
                selector if selector == epochStruckCall::SELECTOR => {
                    (epochStruckCall::abi_decode(&input).unwrap().epoch == recorded.struck).abi_encode()
                }
                selector if selector == signerAtEpochCall::SELECTOR => STRUCK.abi_encode(),
                selector if selector == checkpointSignerCall::SELECTOR => recorded.current.abi_encode(),
                other => panic!("unexpected call {other:?}"),
            };
            json!(Bytes::from(answer))
        }
        other => panic!("unexpected method {other}"),
    };
    Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
}

/// The checkpoint endpoint over a stand-in provider whose vault records `recorded`, and the stand-in's task.
async fn reader(recorded: Recorded) -> (CheckpointRpc, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().route("/", post(answer)).with_state(recorded);
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let cfg: CheckpointSection = toml::from_str(&format!(
        "rpc_url='http://{address}'\nrelayer='0x{}'\nretry_interval='1ms'\nrpc_timeout='2s'",
        "01".repeat(20)
    ))
    .unwrap();
    let domain = CheckpointDomain { chain_id: 31337, vault: AccountId(VAULT) };
    (CheckpointRpc::read_only(&cfg, domain, Address::ZERO, FinalityTag::Latest, 2).unwrap(), server)
}

/// The vault after a strike of epoch 2 retired its signer and promoted epoch 3's.
const PROMOTED: Recorded = Recorded { in_force: 3, current: CURRENT, struck: 2, retired: 2 };

#[tokio::test]
async fn a_strike_and_the_retired_signer_read_as_the_store_and_the_vault_record_them() {
    let (rpc, server) = reader(PROMOTED).await;
    let strikes = rpc.read_strikes(Some(90), crate::checkpoints::strikes::SPAN_BLOCKS).await.unwrap();
    assert_eq!(strikes.next, 101);
    let expected = Strike {
        epoch: 2,
        signer: AccountId(STRUCK.0.0),
        first_seq: 40,
        refused: 2,
        latest: Some(30),
        retired: Some(AccountId(RETIRED.0.0)),
        transaction: engine_core::eip712::B256::repeat_byte(0xab),
        at: (90, 3),
    };
    assert_eq!(strikes.found, [expected]);
    let narrow = rpc.read_strikes(Some(90), 5).await.unwrap();
    assert_eq!(narrow.next, 95, "a read covers at most its span");
    let retired = rpc.read_retired().await.unwrap();
    assert_eq!(retired, Some(Retired { epoch: 2, signer: AccountId(STRUCK.0.0), current: AccountId(CURRENT.0.0) }));
    server.abort();
}

/// A strike of the epoch in force after the guardian retired its signer leaves `struckEpoch` as it was, and the
/// store's record of the struck epoch names it; with neither, nothing is retired.
#[tokio::test]
async fn a_strike_after_the_guardians_retirement_reads_from_the_stores_record() {
    let guardian = Recorded { in_force: 2, current: Address::ZERO, struck: 2, retired: 0 };
    let (rpc, server) = reader(guardian).await;
    let retired = rpc.read_retired().await.unwrap();
    assert_eq!(retired, Some(Retired { epoch: 2, signer: AccountId(STRUCK.0.0), current: AccountId([0; 20]) }));
    server.abort();
    let (rpc, server) = reader(Recorded { in_force: 2, current: CURRENT, struck: 0, retired: 0 }).await;
    assert_eq!(rpc.read_retired().await.unwrap(), None);
    server.abort();
}
