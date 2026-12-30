//! A cold start's backfill from an archive that rejects reads with `429 Too Many Requests`, as a trading server does
//! once a client address passes its request limit.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::http::header::RETRY_AFTER;

use super::*;
use crate::archive::RATE_LIMITED_SENDS;

/// An archive that rejects the first read of each file with `429` serves the whole backfill on the second reads:
/// the start completes, and the copy is the archive's.
#[tokio::test]
async fn a_backfill_whose_reads_are_rejected_once_completes() {
    let operator = scratch_dir("backfill-rate-limited-once-operator");
    ticks(&operator, 9).await;
    let archive = archive_of(&operator, "backfill-rate-limited-once");
    let served = serve_rejecting(&archive, 1).await;
    let dir = scratch_dir("backfill-rate-limited-once-copy");

    start(&followed(&served.url, &served.url), &dir, signers()).await.unwrap();
    assert_eq!(log_entries(&dir), log_entries(&archive), "the copy is not the archive's");
    let asked = served.asked();
    assert!(asked.contains_key(MANIFEST) && asked.len() > 1, "the backfill read no segment: {asked:?}");
    assert!(asked.values().all(|&(sent, rejected)| rejected == 1 && sent == 2), "{asked:?}");
}

/// An archive that rejects every read with `429` fails the start once each origin has rejected the manifest's read
/// `RATE_LIMITED_SENDS` times. The error names the rejections.
#[tokio::test]
async fn a_backfill_whose_reads_are_always_rejected_fails_at_the_limit() {
    let operator = scratch_dir("backfill-rate-limited-always-operator");
    ticks(&operator, 9).await;
    let archive = archive_of(&operator, "backfill-rate-limited-always");
    let (origin, mirror) = (serve_rejecting(&archive, u64::MAX).await, serve_rejecting(&archive, u64::MAX).await);
    let dir = scratch_dir("backfill-rate-limited-always-copy");

    let e = start(&followed(&origin.url, &mirror.url), &dir, signers()).await.unwrap_err();
    let expected = format!("429 Too Many Requests to each of {RATE_LIMITED_SENDS} sends");
    assert!(format!("{e:#}").contains(&expected), "{e:#}");
    let sends = u64::from(RATE_LIMITED_SENDS);
    for served in [&origin, &mirror] {
        assert_eq!(served.asked(), [(MANIFEST.to_owned(), (sends, sends))].into(), "{}", served.url);
    }
}

// ── Helpers ──

/// An archive origin that rejects reads, and what it was asked.
struct Rejecting {
    url: String,
    /// The reads sent for each file asked for, and how many of them were rejected.
    asked: Arc<Mutex<BTreeMap<String, (u64, u64)>>>,
}

impl Rejecting {
    /// The reads sent for each file asked for so far, and how many of them were rejected.
    fn asked(&self) -> BTreeMap<String, (u64, u64)> {
        self.asked.lock().unwrap().clone()
    }
}

/// Serves the archive in `dir`, as `serve` does, but answers the first `rejections` reads of each file with `429`
/// and `Retry-After: 0`.
async fn serve_rejecting(dir: &Path, rejections: u64) -> Rejecting {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (dir, asked) = (dir.to_owned(), Arc::new(Mutex::new(BTreeMap::<String, (u64, u64)>::new())));
    let counts = asked.clone();
    let app = Router::new().route(
        "/v1/archive/{file}",
        get(move |axum::extract::Path(file): axum::extract::Path<String>| {
            let rejected = {
                let mut counts = counts.lock().unwrap();
                let (sent, rejected) = counts.entry(file.clone()).or_default();
                *sent += 1;
                let reject = *rejected < rejections;
                *rejected += u64::from(reject);
                reject
            };
            let path = dir.join(&file);
            async move {
                if rejected {
                    return (StatusCode::TOO_MANY_REQUESTS, [(RETRY_AFTER, "0")]).into_response();
                }
                match std::fs::read(path) {
                    Ok(bytes) => bytes.into_response(),
                    Err(_) => StatusCode::NOT_FOUND.into_response(),
                }
            }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Rejecting { url, asked }
}
