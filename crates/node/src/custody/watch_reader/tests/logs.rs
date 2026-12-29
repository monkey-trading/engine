//! The watcher's read of logs it checks against a hash: every provider that answers is read, so one that leaves a log
//! out cannot hide it while another serves it.

use std::path::Path;

use alloy::primitives::{Address, B256, Bytes};
use alloy::rpc::types::{Filter, Log};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::config::{NodeConfig, RpcProviderSection};
use crate::custody::WatchReader;
use crate::test_support::ANVIL_CONFIG;

/// A loopback provider answering `eth_getLogs` with `logs`, or failing every call when `logs` is none.
async fn provider(logs: Option<Vec<Log>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().route(
        "/",
        axum::routing::post(move |axum::Json(request): axum::Json<Value>| {
            let logs = logs.clone();
            async move {
                let id = request["id"].clone();
                axum::Json(match logs {
                    Some(logs) => json!({ "jsonrpc": "2.0", "id": id, "result": logs }),
                    None => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": "down" } }),
                })
            }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

fn log(data: u8) -> Log {
    let inner =
        alloy::primitives::Log::new_unchecked(Address::repeat_byte(0x0a), vec![B256::ZERO], Bytes::from(vec![data]));
    Log { inner, ..Default::default() }
}

/// A watcher's reader over the providers at `urls`.
fn reader(urls: &[String]) -> WatchReader {
    let mut cfg = NodeConfig::load(Path::new(ANVIL_CONFIG)).expect("the Anvil config loads");
    let evm = cfg.custody.evm.as_mut().expect("EVM custody");
    evm.providers = urls
        .iter()
        .enumerate()
        .map(|(index, url)| {
            toml::from_str::<RpcProviderSection>(&format!("name = 'p{index}'\nrpc_url = '{url}'")).unwrap()
        })
        .collect();
    WatchReader::connect(&cfg.custody, Address::repeat_byte(0x10)).expect("a reader")
}

#[tokio::test]
async fn a_log_one_provider_leaves_out_is_read_from_another() {
    let urls = [provider(Some(Vec::new())).await, provider(Some(vec![log(7)])).await, provider(None).await];
    let logs = reader(&urls).logs(&Filter::new()).await.expect("two providers answer");
    assert_eq!(logs.iter().map(|log| log.inner.data.data.to_vec()).collect::<Vec<_>>(), vec![vec![7]]);
}

#[tokio::test]
async fn no_provider_answering_is_an_error() {
    let urls = [provider(None).await, provider(None).await, provider(None).await];
    assert!(reader(&urls).logs(&Filter::new()).await.is_err());
}
