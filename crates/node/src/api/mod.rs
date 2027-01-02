//! Client API: REST for actions and reads, the operator's admin route, a WebSocket that streams
//! the public log (every sequenced command with its events, every signed checkpoint, every signed
//! withdrawal), the log archive, and account history. Every request passes the limits in `limits`;
//! when the config lists browser origins, `origin` gives them CORS headers and refuses the stream
//! to the rest.

mod access;
pub(crate) mod account;
use account::{account, stake};
mod actions;
mod multi;
use actions::{
    attest_eligibility, cancel_all, cancel_order, close_all, dev_deposit, place_oco, place_order, register_session_key,
    revoke_session_key, set_position_levels, withdraw,
};
use multi::multi_order;
mod admin;
mod archive;
pub use archive::ServedSnapshots;
mod attestation;
mod awards;
mod benchmark_schedule;
mod binary_payouts;
mod distributions;
mod exit;
pub(crate) mod financing;
pub(crate) mod frozen;
mod history;
mod house_state;
mod marks;
mod operator;
mod operator_list;
mod origin;
pub(crate) mod reissue;
mod signing;
mod standby;
pub(crate) use signing::{FrameSignature, Signing};
pub(crate) mod binaries;
pub(crate) mod notes;
mod notice;
mod operating;
mod payouts;
mod preview;
pub(crate) mod pricing;
mod reads;
use reads::markets;
mod state;
mod stats;
mod stream;
mod sub_accounts;
pub(crate) mod trader_view;
mod withdrawal_queue;
pub(crate) mod wrapped;
pub(crate) use stream::{Feed, MAX_BACKFILLS};

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::StatusCode;
use axum::http::header::RETRY_AFTER;
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use engine_core::auth::{ClientAuth, Operator, RequestAuth};
use engine_core::emissions::EmissionSchedule;
use engine_core::merkle::{AccountProof, EntitlementProof};
use engine_core::types::{AccountId, Millis};
use engine_core::{Engine, Fixed};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, broadcast, mpsc, oneshot, watch};
use tracing::field::{Empty, display};
use tracing::{Instrument, Span, info_span};

use crate::clock::Clock;
use crate::history::Reader;
use crate::limits::{ApiLimits, limit_client, read_body};
use crate::log::Manifest;
use crate::sequencer::{self, ClaimAnswer, StreamMsg};
use crate::tee::Attestation;

/// What a never-credited account's refused request is told.
pub(crate) const SETUP_LIMITED: &str = "too many new wallets are being set up; try again later";
/// What a request is told when the engine logs its compact refusal with no reason (`state::logged`).
pub(crate) const NO_REASON: &str = "the request was refused with no reason; it may be sent again";

type ApiResult<T> = Result<Json<T>, ApiError>;

#[derive(Debug)]
pub enum ApiError {
    Unavailable,
    /// The history index is still taking the commands the log held at startup.
    CatchingUp,
    NotFound,
    BadRequest(String),
    /// The node failed to serve the request; the cause is logged where it happened.
    Internal,
    Unauthorized(&'static str),
    Forbidden(&'static str),
    /// Access screening refused an action the node takes without sequencing a command.
    AccessRefused(engine_core::access::AccessReject),
    /// The node does not offer this yet.
    NotImplemented(&'static str),
    /// The answer waits on something that has not happened yet; asking again later may succeed.
    NotReady(&'static str),
    /// A copy of a request the node is still handling; the first copy's answer stands.
    Conflict(&'static str),
    /// A signed request whose nonce is not the account's next.
    InvalidNonce {
        expected: u64,
    },
    /// Over a rate limit; the client may retry after the wait.
    RateLimited(Duration),
    /// A credited account is over the request rate of its volume tier; the client may retry after the
    /// wait.
    TierLimited {
        wait: Duration,
        tier: usize,
        per_second: u32,
    },
    /// A never-credited account's request is over the fresh-account budgets; the client may retry
    /// after the wait.
    SetupLimited(Duration),
    TooManySubscribers,
    BodyTooLarge,
    /// The client did not send the request body within the read timeout.
    BodyTimeout,
}

#[derive(Clone)]
pub struct ApiState {
    /// Build target, so startup cannot admit unsigned requests before queued activation commits.
    pub(crate) protocol: engine_core::protocol::ProtocolVersion,
    pub tx: mpsc::Sender<sequencer::Request>,
    pub stream: broadcast::Sender<Arc<StreamMsg>>,
    pub attestation: Arc<Attestation>,
    /// The vendor collateral for the attestation's quote; `None` when the quote has none (a mock
    /// attestor), and a value of `None` until the first fetch succeeds.
    pub collateral: Option<crate::verify::Served>,
    /// The client auth the log records; `Unsigned` trusts the `account` field.
    pub auth: ClientAuth,
    pub(crate) access: Option<Arc<crate::access::AccessClient>>,
    /// The operator the log records, whose signature every admin request needs.
    pub operator: Operator,
    /// Whether custody is the mock provider, the only one under which `POST /v1/dev/deposit` credits
    /// an account without a chain deposit.
    pub mock_custody: bool,
    /// Mock payouts or EVM custody with the finalized checkpoint gate configured.
    pub payouts_enabled: bool,
    /// The clock a signed request's expiry is checked against; the node gives the sequencer the same
    /// one to stamp commands with.
    pub clock: Arc<dyn Clock>,
    pub log_dir: PathBuf,
    /// The daily snapshots `[daily_snapshots]` publishes, which `/v1/archive/snapshots/` serves; `None`
    /// answers it 404.
    pub daily_snapshots: Option<Arc<ServedSnapshots>>,
    /// The log writer's manifest, held in enclave memory.
    pub manifest: watch::Receiver<Manifest>,
    /// Permits for stream subscribers reading from disk.
    pub backfills: Arc<Semaphore>,
    pub limits: Arc<ApiLimits>,
    pub history: Reader,
    /// The derived marks cache every market's index-mark history is served from.
    pub marks: crate::history::marks::Reader,
    /// The dashboard series, position maps and MONKEY activity, derived from the log in memory.
    pub stats: crate::stats::Stats,
    /// The operator list the custody quorum last read, when `custody.evm.staking.registry.lens` is
    /// configured; `None` answers `/v1/operators` 404.
    pub operators: Option<crate::custody::OperatorsFeed>,
    /// The turn in effect's registered API hostname, read at a finalized block; `None` omits it.
    pub operator_hostname: Option<crate::handover::hostname::HostnameFeed>,
    /// The archive manifest listing proven so far, extended as segments complete.
    pub listing: Arc<tokio::sync::Mutex<Option<crate::log::catalog::CatalogListing>>>,
    /// The bucket `[archive]` names, to whose objects the archive redirects a listed segment the host no longer
    /// holds; `None` keeps every segment to the host.
    pub(crate) archive_objects: Option<crate::archive::Bucket>,
    /// The emission schedule the configured minter was deployed with, its period budget and start, which
    /// `InitEmissions` must match; `None` when the node reads no minter, as without `[checkpoints]`.
    pub minter_schedule: Option<EmissionSchedule>,
    /// The configured staking contract's epoch and cooldown, which `InitStaking` must match; read
    /// when it is sent. `None` when the node reads no staking contract, as under mock custody.
    pub staking_terms: Option<crate::custody::StakingTerms>,
    /// The enclave key and deployment the API signs answers for.
    pub(crate) signing: Arc<Signing>,
    /// What the sequencer and the price feeds publish about their own operation.
    pub(crate) status: crate::status::Status,
}

#[derive(Serialize)]
struct HouseView {
    cash: Fixed,
    nav: Fixed,
    gross_exposure: Fixed,
    #[serde(flatten)]
    figures: crate::stats::HouseFigures,
}

#[derive(Serialize)]
struct NonceView {
    next_nonce: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AmountBody {
    account: AccountId,
    amount: Fixed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionKeyRequest {
    account: AccountId,
    session_key: AccountId,
    expires_at: Millis,
    #[serde(default)]
    auth: Option<RequestAuth>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionKeyRevocationRequest {
    account: AccountId,
    session_key: AccountId,
    #[serde(default)]
    auth: Option<RequestAuth>,
}

impl IntoResponse for ApiError {
    /// A JSON `{ "error": … }` body with the matching status; an invalid nonce also carries the
    /// nonce expected, and a rate-limited one `Retry-After` in whole seconds, rounded up.
    fn into_response(self) -> Response {
        let (status, msg) = match self {
            ApiError::InvalidNonce { expected } => {
                let body = json!({ "error": "invalid nonce", "expected": expected });
                return (StatusCode::CONFLICT, Json(body)).into_response();
            }
            ApiError::AccessRefused(reason) => {
                let body = json!({ "error": "access refused", "reason": reason });
                return (StatusCode::FORBIDDEN, Json(body)).into_response();
            }
            ApiError::RateLimited(wait) => return too_many_requests(wait, "rate limited"),
            ApiError::TierLimited { wait, tier, per_second } => {
                return too_many_requests_at_tier(wait, tier, per_second);
            }
            ApiError::SetupLimited(wait) => return too_many_requests(wait, SETUP_LIMITED),
            ApiError::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "engine unavailable".to_owned()),
            ApiError::CatchingUp => (StatusCode::SERVICE_UNAVAILABLE, "history is catching up with the log".to_owned()),
            ApiError::NotFound => (StatusCode::NOT_FOUND, "not found".to_owned()),
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            ApiError::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned()),
            ApiError::Unauthorized(m) => (StatusCode::UNAUTHORIZED, m.to_owned()),
            ApiError::Forbidden(m) => (StatusCode::FORBIDDEN, m.to_owned()),
            ApiError::TooManySubscribers => (StatusCode::SERVICE_UNAVAILABLE, "too many stream subscribers".to_owned()),
            ApiError::BodyTooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "request body too large".to_owned()),
            ApiError::BodyTimeout => (StatusCode::REQUEST_TIMEOUT, "request body not received in time".to_owned()),
            ApiError::NotImplemented(m) => (StatusCode::NOT_IMPLEMENTED, m.to_owned()),
            ApiError::Conflict(m) => (StatusCode::CONFLICT, m.to_owned()),
            ApiError::NotReady(m) => {
                let body = Json(json!({ "error": m }));
                return (StatusCode::SERVICE_UNAVAILABLE, [(RETRY_AFTER, "5")], body).into_response();
            }
        };
        (status, Json(json!({ "error": msg }))).into_response()
    }
}

/// 429 with `Retry-After` in whole seconds, rounded up, and `message` as the error.
fn too_many_requests(wait: Duration, message: &str) -> Response {
    retry_after(wait, json!({ "error": message }))
}

/// 429 for an account over its volume tier's request rate, naming the tier and its rate.
fn too_many_requests_at_tier(wait: Duration, tier: usize, per_second: u32) -> Response {
    retry_after(wait, json!({ "error": "rate limited", "tier": tier, "requests_per_second": per_second }))
}

/// 429 with `Retry-After` in whole seconds, rounded up, and `body`.
fn retry_after(wait: Duration, body: Value) -> Response {
    let secs = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    (StatusCode::TOO_MANY_REQUESTS, [(RETRY_AFTER, secs.max(1).to_string())], Json(body)).into_response()
}

/// Returns every route, with the request span outermost, then the browser origin check, the per-client rate, the
/// rejection of an unwrapped request under `api.require_wrapped`, the body read, the response signature, and a frozen
/// node's rejection of client requests. `POST /v1/wrapped` sits outside the signature and the frozen check, which run
/// on the request it carries (`wrapped`).
pub fn router(state: ApiState) -> Router {
    let limits = state.limits.clone();
    let routes = routes()
        .with_state(state.clone())
        .layer(from_fn_with_state(limits.clone(), frozen::refuse_when_frozen))
        .layer(DefaultBodyLimit::max(limits.max_body_bytes))
        .layer(from_fn_with_state(state.clone(), signing::sign_responses));
    let wrapped = wrapped::Wrapped { api: state, routes: routes.clone() };
    routes
        .route(engine_wire::wrap::WRAPPED_PATH, post(wrapped::wrapped).with_state(wrapped))
        .layer(from_fn_with_state(limits.clone(), read_body))
        .layer(from_fn_with_state(limits.clone(), wrapped::require_wrapped))
        .layer(from_fn_with_state(limits.clone(), limit_client))
        .layer(from_fn_with_state(limits, origin::browser_origin))
        .layer(from_fn(trace_request))
}

/// Returns every route but `POST /v1/wrapped`, whose handlers take the API's state.
fn routes() -> Router<ApiState> {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/attestation", get(attestation::attestation))
        .route("/v1/attestation/collateral", get(attestation::attestation_collateral))
        .route("/v1/markets", get(markets))
        .route("/v1/status", get(operating::status))
        .route("/v1/notice", get(notice::notice))
        .route("/v1/awards", get(awards::awards))
        .route("/v1/markets/{id}/marks", get(marks::marks))
        .route("/v1/benchmarks", get(benchmarks))
        .route("/v1/benchmarks/schedule", get(benchmark_schedule::schedule))
        .route("/v1/house", get(house))
        .route("/v1/house/positions", get(stats::positions))
        .route("/v1/monkey", get(stats::monkey))
        .route("/v1/monkey/activity", get(stats::activity))
        .route("/v1/monkey/distributions", get(stats::distributions))
        .route("/v1/stats/series", get(stats::series))
        .route("/v1/house/state", get(house_state::house_state))
        .route("/v1/operator", get(operator::operator))
        .route("/v1/standby/vouch", axum::routing::post(standby::vouch))
        .route("/v1/operators", get(operator_list::operators))
        .route("/v1/accounts/{address}", get(account))
        .route("/v1/accounts/{address}/nonce", get(nonce))
        .route("/v1/accounts/{address}/stake", get(stake))
        .route("/v1/accounts/{address}/eligibility", get(access::eligibility))
        .route("/v1/access/holds/{chain_ref}", get(access::hold))
        .route("/v1/access/pending/{chain_ref}", get(access::pending))
        .route("/v1/accounts/{address}/history", get(history::history))
        .route("/v1/accounts/{address}/financing/{seq}", get(financing::financing))
        .route("/v1/accounts/{address}/binary-payouts/{seq}", get(binary_payouts::binary_payouts))
        .route("/v1/accounts/{address}/proof", get(proof))
        .route("/v1/accounts/{address}/emissions", get(emissions))
        .route("/v1/accounts/{address}/distributions", get(distributions::distributions))
        .route("/v1/accounts/{address}/exit", get(exit::exit))
        .route("/v1/accounts/{address}/preview", get(preview::preview))
        .route("/v1/accounts/{address}/preview/multi", get(preview::preview_multi))
        .route("/v1/eligibility", post(attest_eligibility))
        .route("/v1/orders", post(place_order))
        .route("/v1/orders/cancel", post(cancel_order))
        .route("/v1/orders/multi", post(multi_order))
        .route("/v1/orders/oco", post(place_oco))
        .route("/v1/orders/cancel-all", post(cancel_all))
        .route("/v1/positions/close-all", post(close_all))
        .route("/v1/positions/levels", post(set_position_levels))
        .route("/v1/binaries", get(binaries::binaries))
        .route("/v1/notes", get(notes::notes))
        .route("/v1/notes/subscribe", post(notes::subscribe))
        .route("/v1/notes/redeem", post(notes::redeem))
        .route("/v1/session-keys", post(register_session_key).delete(revoke_session_key))
        .route("/v1/sub-accounts", post(sub_accounts::open_sub_account))
        .route("/v1/transfers", post(sub_accounts::transfer))
        .route("/v1/withdrawals", get(withdrawal_queue::queue).post(withdraw))
        .route("/v1/accounts/{address}/withdrawals", get(withdrawal_queue::account))
        .route("/v1/accounts/{address}/payouts", get(payouts::payouts))
        .route("/v1/accounts/{address}/withdrawals/{nonce}/reissue", post(reissue::reissue))
        .route("/v1/admin", post(admin::admin))
        .route("/v1/dev/deposit", post(dev_deposit))
        .route("/v1/stream", get(stream::stream))
        .route("/v1/archive/{file}", get(archive::archive))
        .route("/v1/archive/snapshots/{file}", get(archive::snapshot))
}

/// Opens the request's correlation span; handlers record the account as its `id`.
async fn trace_request(req: Request, next: Next) -> Response {
    let span = info_span!("http", method = %req.method(), path = %req.uri().path(), id = Empty);
    next.run(req).instrument(span).await
}

/// Liveness.
async fn health() -> &'static str {
    "ok"
}

/// Benchmark history and the next rollover; available while startup synchronization waits.
/// Error cases:
/// - the sequencer has stopped
async fn benchmarks(State(s): State<ApiState>) -> ApiResult<engine_core::benchmark::BenchmarkState> {
    Ok(Json(s.read(Engine::benchmark_state).await?))
}

/// House cash, NAV, and gross exposure at the last command, with the open interest, margin and
/// positions, each market's long, short and net, the unrealised result and the traded volume the
/// stats record holds. The long, short, open interest and position figures are those of the last scan, at most
/// `api.stats_light_interval` old, and the margin that of the last full scan; each carries its seq.
/// Error cases:
/// - the sequencer has stopped
async fn house(State(s): State<ApiState>) -> ApiResult<HouseView> {
    let stats = s.stats.clone();
    let view = s
        .query_durable(move |e| HouseView {
            cash: e.house_cash(),
            nav: e.house_nav(),
            gross_exposure: e.house_gross_exposure(),
            figures: stats.house(e),
        })
        .await?;
    Ok(Json(view))
}

/// The nonce the account's next signed request must carry.
/// Error cases:
/// - the address is malformed
/// - the sequencer has stopped
async fn nonce(State(s): State<ApiState>, Path(address): Path<String>) -> ApiResult<NonceView> {
    let id: AccountId = address.parse().map_err(|e| ApiError::BadRequest(format!("{e}")))?;
    Span::current().record("id", display(id));
    let next_nonce = s.read(move |e| e.next_request_nonce(id)).await?;
    Ok(Json(NonceView { next_nonce }))
}

/// The proof of the account's balance and positions, and of its positions' marks, against the
/// state root of the last checkpoint.
/// Error cases:
/// - the address is malformed
/// - no checkpoint under protocol `V9` holds the account
/// - the sequencer has stopped
async fn proof(State(s): State<ApiState>, Path(address): Path<String>) -> ApiResult<AccountProof> {
    let id: AccountId = address.parse().map_err(|e| ApiError::BadRequest(format!("{e}")))?;
    Span::current().record("id", display(id));
    let (reply, rx) = oneshot::channel();
    s.tx.send(sequencer::Request::AccountProof { account: id, reply }).await.map_err(|_| ApiError::Unavailable)?;
    rx.await.map_err(|_| ApiError::Unavailable)?.map(Json).ok_or(ApiError::NotFound)
}

/// The proof of the account's cumulative MONKEY entitlement, as `MonkeyMinter`'s `claimEmissions` takes
/// it, with `accepted_seq`, `newest_seq`, `newest_entitled` and `claimable` saying what it is proven
/// against. The minter checks a claim against the vault's root of the checkpoint named by the proof's `seq`,
/// in the signer epoch in force: the proof is at the checkpoint the vault last recorded in that epoch
/// when the node retained one for the account (from its first request on), and `claimable` is true.
/// Otherwise it is the newest checkpoint's, and the claim waits for the vault to record that seq in
/// the epoch in force, so a client asks again rather than keep it. A proof at the accepted root names
/// the entitlement then, which only grows, so the minter mints that less what it has minted, and the
/// rest on a later claim.
/// Error cases:
/// - the address is malformed
/// - no checkpoint holds an entitlement for the account
/// - the sequencer has stopped
async fn emissions(State(s): State<ApiState>, Path(address): Path<String>) -> ApiResult<ClaimAnswer<EntitlementProof>> {
    let account: AccountId = address.parse().map_err(|e| ApiError::BadRequest(format!("{e}")))?;
    Span::current().record("id", display(account));
    let (reply, rx) = oneshot::channel();
    s.tx.send(sequencer::Request::EntitlementClaim { account, reply }).await.map_err(|_| ApiError::Unavailable)?;
    rx.await.map_err(|_| ApiError::Unavailable)?.map(Json).ok_or(ApiError::NotFound)
}

#[cfg(test)]
mod access_tests;
#[cfg(test)]
mod admin_tests;
#[cfg(test)]
mod archive_tests;
#[cfg(test)]
mod auth_tests;
#[cfg(test)]
mod claim_tests;
#[cfg(test)]
mod closeout_tests;
#[cfg(test)]
mod marks_tests;
#[cfg(test)]
mod origin_tests;
#[cfg(test)]
mod pricing_tests;
#[cfg(test)]
mod proof_tests;
#[cfg(test)]
pub(crate) mod serve_tests;
#[cfg(test)]
mod signing_bench;
#[cfg(test)]
mod signing_tests;
#[cfg(test)]
mod signing_v2_tests;
#[cfg(test)]
mod stats_tests;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod vector_tests;

#[cfg(test)]
mod benchmark_tests;
