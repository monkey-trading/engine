//! Tests of a signed transaction's broadcast through one endpoint. They check that only an answer that rejects the
//! transaction, or says that the endpoint holds it, is definite. Every other error answer is ambiguous, so the caller
//! keeps the transaction.

use serde_json::{Value, json};

use super::*;

/// Serves a loopback endpoint that answers every request with the JSON-RPC error `error`. Returns its URL.
async fn answering(error: Value) -> String {
    use axum::{Json, Router, routing::post};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let answer = move |Json(request): Json<Value>| {
        let error = error.clone();
        async move { Json(json!({"jsonrpc": "2.0", "id": request["id"], "error": error})) }
    };
    tokio::spawn(async move { axum::serve(listener, Router::new().route("/", post(answer))).await.unwrap() });
    url
}

#[tokio::test]
async fn a_gateway_timeout_answered_as_a_json_rpc_error_is_ambiguous_and_a_rejection_is_definite() {
    let raw = Bytes::from(vec![0x02, 0x01]);
    let timeout = rpc_at(&answering(json!({"code": -32000, "message": "504 Gateway Timeout"})).await);
    let ambiguous = timeout.send_raw(&raw).await;
    assert!(ambiguous.is_err(), "the endpoint may hold the transaction: {ambiguous:?}");
    let forwarded = rpc_at(&answering(json!({"code": -32000, "message": "request timed out"})).await);
    assert!(forwarded.send_raw(&raw).await.is_err(), "a timeout after forwarding is ambiguous too");
    let low = json!({"code": -32000, "message": "nonce too low: next nonce 4, tx nonce 3"});
    let rejecting = rpc_at(&answering(low).await);
    let reason = rejecting.send_raw(&raw).await.expect("a definite answer").expect_err("a rejection");
    assert!(reason.contains("nonce too low"), "{reason}");
    let held = rpc_at(&answering(json!({"code": -32000, "message": "already known"})).await);
    let reason = held.send_raw(&raw).await.expect("a definite answer").expect_err("an answer naming the holding");
    assert!(reason.contains("already known"), "{reason}");
}
