//! The worker's signature against a stand-in node that refuses the first nonce it is given, as when the benchmark
//! worker or a hand-signed change signed first.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use engine_core::command::AdminRequest;
use engine_core::event::Event;
use serde_json::json;
use tokio::net::TcpListener;

use super::*;
use crate::test_support::dev_config;
use crate::tls::{TlsIdentity, serve};

/// A node whose operator nonce moves on by `skip` every time it is read, as another signer's request would, and which
/// refuses a request that is not on the nonce it holds.
struct Stand {
    nonce: AtomicU64,
    reads: AtomicU64,
    skip_reads: u64,
    posts: AtomicU64,
    reject_in_events: bool,
}

async fn nonce(State(stand): State<Arc<Stand>>) -> Json<serde_json::Value> {
    let read = stand.reads.fetch_add(1, Ordering::SeqCst) + 1;
    let next = stand.nonce.load(Ordering::SeqCst);
    // The first `skip_reads` readers are overtaken before they submit.
    if read <= stand.skip_reads {
        stand.nonce.fetch_add(1, Ordering::SeqCst);
    }
    Json(json!({ "next_nonce": next }))
}

async fn admin(State(stand): State<Arc<Stand>>, Json(request): Json<AdminRequest>) -> Response {
    stand.posts.fetch_add(1, Ordering::SeqCst);
    let expected = stand.nonce.load(Ordering::SeqCst);
    if request.auth.nonce != expected {
        if stand.reject_in_events {
            let reason = format!("invalid nonce: expected {expected}");
            return Json(vec![Event::AdminRejected { reason }]).into_response();
        }
        return (StatusCode::CONFLICT, Json(json!({ "error": "invalid nonce", "expected": expected }))).into_response();
    }
    stand.nonce.fetch_add(1, Ordering::SeqCst);
    Json(vec![Event::AdminApplied]).into_response()
}

async fn set_against(skip_reads: u64, reject_in_events: bool) -> (anyhow::Result<AdminRequest>, Arc<Stand>) {
    let stand = Arc::new(Stand {
        nonce: AtomicU64::new(7),
        reads: AtomicU64::new(0),
        skip_reads,
        posts: AtomicU64::new(0),
        reject_in_events,
    });
    let operator = dev_config().operator().unwrap();
    // The log records the dev operator's ML-DSA-65 key id, so the worker signs with both halves.
    let recorded = json!({ "pq_key_id": operator.pq_key_id });
    let app = Router::new()
        .route("/v1/operator", get(move || std::future::ready(Json(recorded.clone()))))
        .route("/v1/accounts/{address}/nonce", get(nonce))
        .route("/v1/admin", post(admin))
        .with_state(stand.clone());
    let tls = TlsIdentity::generate().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap()).parse().unwrap();
    let limits = Arc::new(crate::limits::ApiLimits::new(&dev_config().api));
    tokio::spawn(serve(listener, tls.acceptors.clone(), app, limits, dev_config().api));
    let node = NodeApi { url, pin: tls.public_key_sha256 };
    let key = k256::ecdsa::SigningKey::from_slice(&[0x42; 32]).unwrap();
    let pq = operator.pq_key_id.map(|_| crate::admin::PqKey::twin(&key));
    let admin = AdminSigner::from_key(key, pq);
    let clock = || 1_792_504_800_000;
    let signer = Signer { node: &node, admin: &admin, operator: &operator, clock: &clock };
    (signer.set(1, 4500).await, stand)
}

#[tokio::test]
async fn a_level_whose_nonce_another_signer_took_is_signed_again_on_the_next_one() {
    let (result, stand) = set_against(1, false).await;
    let request = result.unwrap();
    assert_eq!((request.auth.nonce, stand.posts.load(Ordering::SeqCst)), (8, 2), "refused once, then taken");
    let (result, stand) = set_against(2, true).await;
    assert_eq!(result.unwrap().auth.nonce, 9, "a refusal in the engine's events is met the same way");
    assert_eq!(stand.posts.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_nonce_taken_every_time_gives_up_after_a_few_signatures() {
    let (result, stand) = set_against(u64::MAX, false).await;
    let error = format!("{:#}", result.unwrap_err());
    assert!(error.contains("invalid nonce"), "{error}");
    assert_eq!(stand.posts.load(Ordering::SeqCst), 1 + crate::admin::nonce::NONCE_RETRIES as u64);
}

#[tokio::test]
async fn a_refusal_that_is_not_about_the_nonce_is_not_retried() {
    assert!(!crate::admin::nonce::nonce_conflict(&anyhow::anyhow!("the engine rejected the level 1: out of range")));
    assert!(crate::admin::nonce::nonce_conflict(&anyhow::anyhow!(
        "POST /v1/admin: 409 Conflict {{\"error\":\"invalid nonce\"}}"
    )));
}
