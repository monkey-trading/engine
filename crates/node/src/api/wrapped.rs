//! `POST /v1/wrapped`, the route that accepts a client's request wrapped to the enclave's attested encryption key
//! (`engine_wire::wrap`). A party that reads the TLS traffic with a certificate the client trusts then reads neither
//! the request nor its answer.
//!
//! The body is the wrapped JSON of the request as the client would send it unwrapped. That JSON holds the method, the
//! path and query, the challenge, the version and the body. The handler opens it inside the enclave. It then runs the
//! request through the same routes, frozen check and response signing as an unwrapped request. Last, it wraps the
//! whole answer, with its status, headers and body, to the answer key that the request carries. The signature covers
//! the plaintext request and answer exactly as it covers an unwrapped one, so a client unwraps and then verifies as
//! before.
//!
//! The outer request passes the browser origin check, the per-client rate limit and the body read, like any other
//! request. Its body limit leaves room for the wrapping (`body_limit`), and the body it carries is held to
//! `api.max_body_bytes`. These are the outer answers:
//!
//! - A request that does not open is rejected with a 400 in the clear, because the enclave has no key to wrap an
//!   answer to.
//! - Every answer to a request that opens is wrapped, with the outer status 200. This includes the rejection of what
//!   the request carries.
//! - An answer that cannot be read or wrapped is a 500 in the clear, with the Critical alert `wrapped_answer_failed`.
//!
//! A wrapped request may not specify these paths:
//!
//! - this route again;
//! - the stream, which upgrades a connection;
//! - the archive, whose files are public and too large to hold in memory;
//! - from a browser, the operator's admin route. A browser's request carries its `Origin`, and the browser origin
//!   check never opens that route to a browser (`origin`).
//!
//! With `api.require_wrapped` set, `require_wrapped` rejects every unwrapped request but those to the routes that
//! `UNWRAPPED` lists. They are the attestation from which a client learns the key, the routes of the node's own tools,
//! and the routes of public files. This module leaves the stream's wrapping to `stream::wrapped`.

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ORIGIN};
use axum::http::{HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use engine_wire::wrap::{EnclaveEnd, Exchange, InnerAnswer, InnerRequest, WRAPPED_PATH, unwrap};
use engine_wire::{CHALLENGE_HEADER, VERSION_HEADER};
use hpke::rand_core::UnwrapErr;
use serde_json::json;
use tower::ServiceExt;
use tracing::{debug, error};

use crate::api::{ApiError, ApiState};
use crate::limits::ApiLimits;

/// The bytes that a wrapped request's body may hold beyond four thirds of `api.max_body_bytes`, which is the base64 of
/// the largest inner body. The allowance covers the suite, the encapsulation, the answer key, the tag, the framing and
/// its padding. It also covers the JSON's other fields, among them a path of up to about 12 KiB.
const WRAP_ALLOWANCE: usize = 16 * 1024;

/// The routes that an unwrapped request may still reach under `api.require_wrapped`, beside the archive (`ARCHIVE`),
/// whose files are public. A client reads the encryption key from the attestation. A stream connection opens in the
/// clear and wraps its quote requests (`stream::wrapped`). The operator's tools send to the admin route. The vouch
/// route is a member-to-member route whose request and answer hold only what the member then publishes on chain, so
/// wrapping hides nothing.
const UNWRAPPED: [&str; 7] = [
    "/v1/attestation",
    "/v1/attestation/collateral",
    "/v1/health",
    "/v1/stream",
    "/v1/admin",
    "/v1/standby/vouch",
    WRAPPED_PATH,
];
/// The prefix of every archive route's path.
const ARCHIVE: &str = "/v1/archive/";
/// The operator's admin route, which a browser may not reach wrapped either.
const ADMIN: &str = "/v1/admin";

/// What the wrapped route holds: the API's state, and the routes a request it opens runs through.
#[derive(Clone)]
pub(super) struct Wrapped {
    pub api: ApiState,
    pub routes: Router,
}

/// Marks the outer answer to a wrapped request whose inner method changes nothing. The per-client layer then does
/// not time it as a signed request (`limits::limit_client`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct WrappedRead;

/// Returns the most bytes a request to `WRAPPED_PATH` may hold, for `max_body_bytes` of inner body.
pub(crate) fn body_limit(max_body_bytes: usize) -> usize {
    max_body_bytes.saturating_mul(4) / 3 + WRAP_ALLOWANCE
}

/// Rejects an unwrapped request to a route that `UNWRAPPED` does not list, with a 403 in the clear, while
/// `api.require_wrapped` is set. Such a request carries no answer key, so its rejection cannot be wrapped.
pub(super) async fn require_wrapped(State(limits): State<Arc<ApiLimits>>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    if limits.require_wrapped && !UNWRAPPED.contains(&path) && !path.starts_with(ARCHIVE) {
        let error = "this server takes every request wrapped to its attested encryption key: send it to /v1/wrapped";
        return (StatusCode::FORBIDDEN, axum::Json(json!({ "error": error }))).into_response();
    }
    next.run(req).await
}

/// Opens a wrapped request, runs what it carries, and answers with the answer wrapped (see the module docs).
pub(super) async fn wrapped(State(wrapped): State<Wrapped>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    // `read_body` has already read the body, under `body_limit`, so this only moves it out of the request.
    let Ok(body) = to_bytes(body, usize::MAX).await else {
        return ApiError::BadRequest("unreadable request body".into()).into_response();
    };
    let key = wrapped.api.signing.decryption_key();
    let (plaintext, mut end) = match unwrap(key, Exchange::Request, &body, &mut UnwrapErr(getrandom::SysRng)) {
        Ok(opened) => opened,
        Err(e) => {
            debug!("a wrapped request did not open: {e}");
            let refusal = format!("the wrapped request does not open under this enclave's encryption key: {e}");
            return ApiError::BadRequest(refusal).into_response();
        }
    };
    // The admin route is never opened to a browser (`origin`), and a browser's request carries its origin.
    let from_browser = parts.headers.contains_key(ORIGIN);
    let max_body_bytes = wrapped.api.limits.max_body_bytes;
    let (inner, method) = match inner_request(&plaintext, from_browser, max_body_bytes) {
        Ok(request) => {
            let method = request.method().clone();
            let mut request = request;
            *request.extensions_mut() = parts.extensions;
            (request, method)
        }
        Err(refusal) => {
            // A refused `HEAD` request's answer carries no body either, as every `HEAD` answer does.
            let head = InnerRequest::decode(&plaintext).is_ok_and(|carried| carried.method == "HEAD");
            let method = if head { Method::HEAD } else { Method::GET };
            return answer(&mut end, refusal.into_response(), &method).await;
        }
    };
    let response = match wrapped.routes.oneshot(inner).await {
        Ok(response) => response,
        Err(infallible) => match infallible {},
    };
    answer(&mut end, response, &method).await
}

/// Returns the request `plaintext` carries, as the routes take it, from a browser when `from_browser`.
/// Error cases:
/// - it is not the JSON of an `InnerRequest`, its method is not `GET`, `HEAD`, `POST` or `DELETE`, its path is not
///   under `/v1/` or is one that a wrapped request may not specify, or its challenge or version is not a header value
/// - its body is longer than `max_body_bytes`, as an unwrapped request's may not be
/// - its path is the operator's admin route, and it comes from a browser
fn inner_request(plaintext: &[u8], from_browser: bool, max_body_bytes: usize) -> Result<Request, ApiError> {
    let carried = InnerRequest::decode(plaintext)
        .map_err(|e| ApiError::BadRequest(format!("the wrapped request is not a request: {e}")))?;
    let method = match carried.method.as_str() {
        "GET" => Method::GET,
        "HEAD" => Method::HEAD,
        "POST" => Method::POST,
        "DELETE" => Method::DELETE,
        other => {
            return Err(ApiError::BadRequest(format!(
                "a wrapped request's method is GET, HEAD, POST or DELETE, not {other}"
            )));
        }
    };
    if carried.body.len() > max_body_bytes {
        return Err(ApiError::BodyTooLarge);
    }
    let uri: Uri = carried.path.parse().map_err(|_| ApiError::BadRequest("the wrapped path is not a path".into()))?;
    let path = uri.path();
    let refused = uri.scheme().is_some()
        || uri.authority().is_some()
        || !path.starts_with("/v1/")
        || [WRAPPED_PATH, "/v1/stream"].contains(&path)
        || path.starts_with(ARCHIVE);
    if refused {
        return Err(ApiError::BadRequest(format!("a wrapped request may not name {path}")));
    }
    if from_browser && path == ADMIN {
        return Err(ApiError::Forbidden("the operator's admin route is not open to a browser"));
    }
    let mut request = Request::builder().method(method).uri(uri);
    let header = |value: &str| {
        HeaderValue::from_str(value).map_err(|_| ApiError::BadRequest("a wrapped header is not a header value".into()))
    };
    if let Some(challenge) = &carried.challenge {
        request = request.header(CHALLENGE_HEADER, header(challenge)?);
    }
    if let Some(version) = &carried.version {
        request = request.header(VERSION_HEADER, header(version)?);
    }
    // Every API route reads its body as JSON, and a client that does not wrap sends this header with it.
    if !carried.body.is_empty() {
        request = request.header(CONTENT_TYPE, "application/json");
    }
    request.body(Body::from(carried.body)).map_err(|_| ApiError::BadRequest("the wrapped request is malformed".into()))
}

/// Returns the outer answer, with status 200. Its body is `response`, the answer to a request of `method`, as an
/// `InnerAnswer` wrapped to `end`'s answer key. The outer answer carries the marks by which the per-client layer times
/// a reply, and `WrappedRead` when `method` changes nothing. A `HEAD` answer carries no body, because hyper sends none
/// for an unwrapped one and its signature covers none.
async fn answer(end: &mut EnclaveEnd, response: Response, method: &Method) -> Response {
    let (parts, body) = response.into_parts();
    // Every route that a wrapped request may specify answers from memory.
    let Ok(body) = to_bytes(body, usize::MAX).await else {
        error!(alert = "wrapped_answer_failed", "reading the body of an answer to a wrapped request");
        return ApiError::Internal.into_response();
    };
    let body = if *method == Method::HEAD { Default::default() } else { body };
    let reads = !matches!(*method, Method::POST | Method::DELETE);
    let headers = parts
        .headers
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
        .collect();
    let inner = InnerAnswer { status: parts.status.as_u16(), headers, body: body.to_vec() };
    let sealed = match end.wrap(&inner.encode()) {
        Ok(sealed) => sealed,
        Err(e) => {
            error!(alert = "wrapped_answer_failed", "wrapping an answer: {e}");
            return ApiError::Internal.into_response();
        }
    };
    let mut outer = Response::new(Body::from(sealed));
    *outer.extensions_mut() = parts.extensions;
    if reads {
        outer.extensions_mut().insert(WrappedRead);
    }
    let headers = outer.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    outer
}

#[cfg(test)]
mod tests;
