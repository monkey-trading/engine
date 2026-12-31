use std::cell::Cell;

use tokio::time::Instant;

use super::*;

const URL: &str = "https://archive.example/v1/archive/manifest.jsonl";

/// An answer of `status`, with `retry_after` as its `Retry-After` when given.
fn answer(status: StatusCode, retry_after: Option<&'static str>) -> Response {
    let mut answer = axum::http::Response::builder().status(status);
    if let Some(retry_after) = retry_after {
        answer = answer.header(RETRY_AFTER, retry_after);
    }
    Response::from(answer.body(String::new()).expect("an answer"))
}

/// Sends a request whose first `rejected` sends are answered `429` with `retry_after`, and the rest `then`. Returns
/// its answer, how many sends it took, and how long it waited in all.
async fn read(
    rejected: u32,
    retry_after: Option<&'static str>,
    then: StatusCode,
) -> (anyhow::Result<Response>, u32, Duration) {
    let (started, sent) = (Instant::now(), Cell::new(0));
    let read = retry_rate_limited(URL, || async {
        sent.set(sent.get() + 1);
        Ok(answer(if sent.get() <= rejected { StatusCode::TOO_MANY_REQUESTS } else { then }, retry_after))
    })
    .await;
    (read, sent.get(), started.elapsed())
}

/// The wait is the number of seconds that `Retry-After` gives, cut to `MAX_WAIT`. When it gives none, or a value this
/// reader does not take, the wait is `BACKOFF` doubled for each earlier `429`, at most `MAX_WAIT`.
#[test]
fn the_wait_is_the_retry_after_or_a_doubling_backoff_and_at_most_the_longest() {
    let header = |value: &'static str| Some(HeaderValue::from_static(value));
    let cases = [
        (header("3"), 1, Duration::from_secs(3)),
        (header(" 7 "), 4, Duration::from_secs(7)),
        (header("0"), 2, Duration::ZERO),
        (header("3600"), 1, MAX_WAIT),
        (None, 1, BACKOFF),
        (None, 2, BACKOFF * 2),
        (None, 4, BACKOFF * 8),
        (None, 6, MAX_WAIT),
        (None, u32::MAX, MAX_WAIT),
        (header("Wed, 21 Oct 2026 07:28:00 GMT"), 3, BACKOFF * 4),
        (header("-1"), 1, BACKOFF),
        (header("1.5"), 1, BACKOFF),
    ];
    for (retry_after, rejected, expected) in cases {
        assert_eq!(wait(retry_after.as_ref(), rejected), expected, "{retry_after:?} after {rejected}");
    }
}

/// An answer other than `429`, a success or an error, is returned after one send and no wait.
#[tokio::test(start_paused = true)]
async fn an_answer_other_than_429_is_returned_at_once() {
    for status in [StatusCode::OK, StatusCode::NOT_FOUND, StatusCode::SERVICE_UNAVAILABLE] {
        let (read, sent, waited) = read(0, None, status).await;
        assert_eq!(read.unwrap().status(), status);
        assert_eq!((sent, waited), (1, Duration::ZERO), "{status}");
    }
}

/// A request rejected with `429` is sent again after the wait that each rejection asks for: the backoff with no
/// `Retry-After`, the seconds it gives, or `MAX_WAIT` for a longer one.
#[tokio::test(start_paused = true)]
async fn a_rejected_request_is_sent_again_after_each_wait() {
    let cases =
        [(None, BACKOFF * (1 + 2 + 4 + 8)), (Some("2"), Duration::from_secs(4 * 2)), (Some("600"), MAX_WAIT * 4)];
    for (retry_after, expected) in cases {
        let (read, sent, waited) = read(RATE_LIMITED_SENDS - 1, retry_after, StatusCode::OK).await;
        assert_eq!(read.unwrap().status(), StatusCode::OK, "{retry_after:?}");
        assert_eq!((sent, waited), (RATE_LIMITED_SENDS, expected), "{retry_after:?}");
    }
}

/// A request rejected with `429` at every send fails after `RATE_LIMITED_SENDS` sends, with an error that names the
/// URL and the number of sends.
#[tokio::test(start_paused = true)]
async fn a_request_rejected_at_every_send_fails_at_the_limit() {
    let (read, sent, _) = read(u32::MAX, Some("0"), StatusCode::OK).await;
    let e = read.unwrap_err();
    assert_eq!(sent, RATE_LIMITED_SENDS);
    let expected = format!("{URL} answered 429 Too Many Requests to each of {RATE_LIMITED_SENDS} sends");
    assert_eq!(format!("{e:#}"), expected);
}

/// A send that fails ends the request with its error, and nothing more is sent.
#[tokio::test(start_paused = true)]
async fn a_failed_send_ends_the_request() {
    let sent = Cell::new(0);
    let read = retry_rate_limited(URL, || async {
        sent.set(sent.get() + 1);
        anyhow::bail!("archive fetch timed out")
    })
    .await;
    assert_eq!(format!("{:#}", read.unwrap_err()), "archive fetch timed out");
    assert_eq!(sent.get(), 1);
}
