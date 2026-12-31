//! The checkpoint endpoint's wait for a transaction to land, against a stand-in endpoint.

use std::sync::Mutex;

use alloy::primitives::Address;

use crate::dispute::chain::Submits;

/// A wait ends as dropped only once the endpoint knows nothing of the transaction at two checks in a row. A check that
/// finds the transaction resets the count, and a check whose read fails leaves it as it is. The first transaction is
/// unknown at every check, so its wait ends at the second. The second is known between unknown answers and then lands.
/// The third has a lookup that fails between two unknown answers, so its wait ends at the third check.
#[tokio::test]
async fn a_wait_ends_as_dropped_only_at_the_second_unknown_answer_in_a_row() {
    use alloy::primitives::B256;
    use std::collections::HashMap;
    use std::sync::Arc;
    let (always_unknown, flickers, fails_once) = (B256::repeat_byte(1), B256::repeat_byte(2), B256::repeat_byte(3));
    // How often each method has been asked about each transaction.
    let asked: Arc<Mutex<HashMap<(String, B256), u32>>> = Arc::default();
    let counted = asked.clone();
    let answer = move |axum::Json(request): axum::Json<serde_json::Value>| {
        let counted = counted.clone();
        async move {
            let id = request["id"].clone();
            let reply = |result| serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result});
            let method = request["method"].as_str().unwrap().to_owned();
            let hash: B256 = serde_json::from_value(request["params"][0].clone()).unwrap();
            let nth = {
                let mut counted = counted.lock().unwrap();
                let nth = counted.entry((method.clone(), hash)).or_default();
                *nth += 1;
                *nth
            };
            axum::Json(match method.as_str() {
                // The flickering transaction lands at its 36th poll, after the lookups at the 10th, 20th and 30th.
                "eth_getTransactionReceipt" if hash == flickers && nth >= 36 => reply(serde_json::json!({
                    "type": "0x2", "status": "0x1", "cumulativeGasUsed": "0x5208", "logs": [],
                    "logsBloom": format!("0x{}", "00".repeat(256)), "transactionHash": hash,
                    "transactionIndex": "0x0", "blockHash": B256::repeat_byte(9), "blockNumber": "0x7",
                    "gasUsed": "0x5208", "effectiveGasPrice": "0x1", "from": Address::ZERO,
                    "to": Address::ZERO, "contractAddress": null
                })),
                "eth_getTransactionByHash" if hash == flickers && nth % 2 == 0 => reply(serde_json::json!({})),
                "eth_getTransactionByHash" if hash == fails_once && nth == 2 => serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32000, "message": "temporarily unavailable"}
                }),
                _ => reply(serde_json::Value::Null),
            })
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().fallback(axum::routing::post(answer))).await.unwrap()
    });
    let section: crate::config::CheckpointSection = toml::from_str(&format!(
        "rpc_url = '{url}'\nrelayer = '{}'\nretry_interval = '1s'\nrpc_timeout = '2s'",
        Address::ZERO
    ))
    .unwrap();
    let endpoint = crate::dispute::chain::Endpoint::checkpoint(&section, Address::repeat_byte(1), 31_337).unwrap();
    let (dropped, landed, failed) = tokio::join!(
        Submits::landed(&endpoint, always_unknown),
        Submits::landed(&endpoint, flickers),
        Submits::landed(&endpoint, fails_once)
    );
    let lookups = |hash| asked.lock().unwrap()[&("eth_getTransactionByHash".to_owned(), hash)];
    assert!(format!("{:#}", dropped.unwrap_err()).contains("dropped"));
    assert_eq!(lookups(always_unknown), 2, "the wait stayed open after the first unknown answer");
    assert_eq!(landed.unwrap(), 7, "a known answer between unknown ones kept the wait open");
    assert!(format!("{:#}", failed.unwrap_err()).contains("dropped"));
    assert_eq!(lookups(fails_once), 3, "a failed lookup counted as neither known nor unknown");
}
