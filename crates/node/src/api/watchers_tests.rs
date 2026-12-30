//! These tests read `GET /v1/watchers` through the router. A node that lists no watcher answers 404. A node that lists
//! watchers gives each one's state.

use std::net::SocketAddr;
use std::sync::Arc;

use alloy::primitives::{Address, B256};
use axum::body::{Body, to_bytes};
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use tower::ServiceExt;

use crate::clock::test_clock::TestClock;
use crate::config::WatcherSection;

/// Answers `uri` through the router over `state`, with its status and its body as JSON.
async fn get(state: crate::api::ApiState, uri: &str) -> (StatusCode, Value) {
    let app = crate::api::router(state).layer(MockConnectInfo("127.0.0.1:1234".parse::<SocketAddr>().unwrap()));
    let response = app.oneshot(Request::get(uri).body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn the_watchers_route_answers_404_without_a_list_and_each_listed_watchers_state_with_one() {
    let (state, _requests) = crate::api::tests::api_state(true);
    assert_eq!(get(state.clone(), "/v1/watchers").await.0, StatusCode::NOT_FOUND);

    let listed = WatcherSection {
        url: "https://watcher-a.example".to_owned(),
        address: Address::repeat_byte(1),
        pq_key_id: B256::repeat_byte(2),
        danger_accept_invalid_certs: false,
    };
    let mut listing = state;
    listing.watchers =
        Some(crate::watchers::Feed::new(&[listed], (31_337, [3; 20]), Arc::new(TestClock::default()), None).0);
    let (status, body) = get(listing, "/v1/watchers").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["healthy"].as_u64(), body["interval_ms"].as_u64()), (Some(0), Some(30_000)));
    let watcher = &body["watchers"][0];
    assert_eq!(watcher["url"], "https://watcher-a.example");
    assert_eq!(watcher["address"], format!("{:#x}", Address::repeat_byte(1)));
    assert_eq!(watcher["state"], "silent", "a watcher not read yet is silent: {watcher}");
    assert!(watcher["status"].is_null(), "{watcher}");
}
