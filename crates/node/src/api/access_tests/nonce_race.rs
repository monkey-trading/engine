//! Two copies of one signed order, posted at once, fill once.

use super::*;

#[tokio::test]
async fn concurrent_signed_orders_cannot_fill_twice_from_one_nonce() {
    let node = Node::start("access-nonce-race", true).await;
    let client = key(1);
    let account = eip712::address(client.verifying_key());
    node.onboard(&client).await;
    let request = order(&client, 1);
    let (first, second) = tokio::join!(node.post("/v1/orders", request.clone()), node.post("/v1/orders", request));
    let mut fills = 0;
    for (status, events) in [first, second] {
        if status == StatusCode::CONFLICT {
            let copy = json!({"error":"the same request is already being screened"});
            assert!(events == json!({"error":"invalid nonce","expected":2}) || events == copy, "{events}");
        } else {
            assert_eq!(status, StatusCode::OK);
            for event in events.as_array().unwrap() {
                if event["type"] == "fill" {
                    fills += 1;
                }
                if event["type"] == "order_rejected" {
                    assert_eq!(event["reason"], json!({"kind":"invalid_nonce","expected":2}));
                }
            }
        }
    }
    assert_eq!(fills, 1);
    assert_eq!(
        node.state
            .query(move |engine| (engine.next_request_nonce(account), engine.accounts()[&account].positions[&1].qty))
            .await
            .unwrap(),
        (2, "0.01".parse().unwrap())
    );
    assert_eq!(replay(&node.entries()).unwrap().engine.next_request_nonce(account), 2);
}
