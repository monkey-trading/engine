//! Limits on the public API: request and connection rates per client, request rates per account,
//! request body size and read time, open connections, stream subscribers, and the browser origins
//! allowed. A client is its socket peer's IP, or the address a trusted proxy's PROXY protocol header
//! names, never a forwarding header, which the untrusted host could forge; an IPv6 client counts by
//! its /64, the block one host is usually given. Limiters live in enclave memory
//! and start empty on every boot. They read the host's clock, which the host could skew; the host
//! controls the network anyway, so the limits bound clients, not the host. Each request checks its
//! limits on its own task, so the limiters are shared rather than owned by one task: routing every
//! check through an owner would put a channel round trip and a single queue in front of every
//! request.

use std::collections::{BTreeSet, HashMap};
use std::error::Error;
use std::fmt::Display;
use std::hash::Hash;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use engine_core::types::AccountId;
use engine_core::volume_tier::RequestLimit;
use governor::clock::{Clock, DefaultClock};
use governor::middleware::NoOpMiddleware;
use governor::state::keyed::DashMapStateStore;
use governor::{Quota, RateLimiter};
use http_body_util::LengthLimitError;
use prometheus_client::metrics::histogram::Histogram;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{interval, timeout};
use tracing::{debug, warn};

use crate::api::ApiError;
use crate::config::{ApiSection, Budget, RateLimit};
use crate::metrics::{LATENCY_BUCKETS, LatencyMetrics};

mod tier;
use tier::TierBuckets;

/// How often the rate limiters forget clients and accounts whose buckets have refilled.
const RETAIN_EVERY: Duration = Duration::from_secs(10);
/// Least time between two raises of one alert.
const ALERT_EVERY: Duration = Duration::from_secs(60);
pub(crate) const SHARED_CAP_FULL: &str = "a cap every client shares is full; clients are being refused";

/// Most quote reads, across all connections, queued at the sequencer at once. The sequencer runs the
/// reads of a batch after its commands, so this bounds the time a command waits behind them to this
/// many reads (`quotes::bench`).
pub(crate) const QUOTE_READS_IN_FLIGHT: usize = 4;

type KeyedLimiter<K, C> = RateLimiter<K, DashMapStateStore<K>, C, NoOpMiddleware<<C as Clock>::Instant>>;

/// The limits checked per connection, per request, and per stream subscription.
pub struct ApiLimits<C: Clock = DefaultClock> {
    per_ip: KeyedLimiter<IpAddr, C>,
    per_account: KeyedLimiter<AccountId, C>,
    /// Session-key requests for an account, whatever key signs them: one bucket per account at
    /// the per-account rate, separate from the account's own, so keys cannot multiply its
    /// allowance and a flooding key cannot starve the wallet's requests.
    session_accounts: KeyedLimiter<AccountId, C>,
    /// From `V66`, the buckets of a credited account whose tier names a request rate, in place of the
    /// two above: its own, and its session keys' together.
    tier_accounts: TierBuckets<C>,
    tier_session_accounts: TierBuckets<C>,
    /// The fresh-account budgets (`api.fresh_accounts`): all clients' shared budget, each client's
    /// share of it, and the rate of a paid account's declarations.
    initial_accounts: KeyedLimiter<(), C>,
    initial_accounts_full: ThrottledAlert,
    initial_per_ip: KeyedLimiter<IpAddr, C>,
    paid_declarations: KeyedLimiter<AccountId, C>,
    paid_per_ip: KeyedLimiter<IpAddr, C>,
    paid_declarations_shared: KeyedLimiter<(), C>,
    paid_declarations_full: ThrottledAlert,
    per_ip_connections: KeyedLimiter<IpAddr, C>,
    subscribers: Arc<Semaphore>,
    subscribers_full: ThrottledAlert,
    /// A client gets this long to send a request's body.
    read_timeout: Duration,
    /// A stream subscriber that takes longer than this to take a message is disconnected.
    pub send_timeout: Duration,
    pub max_body_bytes: usize,
    /// The least time between quote messages to one connection, and the most markets it may ask for.
    pub quote_interval: Duration,
    pub quote_max_markets: usize,
    /// Permits for quote reads queued at the sequencer, shared by every connection.
    quote_reads: Arc<Semaphore>,
    /// The browser origins `api.allowed_origins` lists.
    allowed_origins: BTreeSet<String>,
    /// Each signed request's time from its admission to its reply, and each live stream message's
    /// from its stamp to its send to a subscriber (`with_timing`).
    request_seconds: Histogram,
    stream_seconds: Histogram,
    /// Whether the node admits no client request (`run --frozen`, `api::frozen`).
    pub(crate) frozen: bool,
    /// Set once a strike has retired this node's signer, from when the node admits no client request either.
    pub(crate) struck: StrikeFreeze,
}

/// Whether a strike retired this node's signer: set once by the checkpoint worker when the vault's checkpoint store
/// records it, and never cleared, as nothing this process signs counts again. From then the API admits no client
/// request, as `run --frozen` does (`api::frozen`). Shared by the worker and the API, which each hold a clone.
#[derive(Clone, Debug, Default)]
pub(crate) struct StrikeFreeze(Arc<AtomicBool>);

/// Open connections, in total and per client.
pub struct ConnectionCaps {
    total: Arc<Semaphore>,
    /// Open connections per client. Locked only to count one in or out, never across an await.
    per_client: Mutex<HashMap<IpAddr, usize>>,
    max_per_client: usize,
    full: ThrottledAlert,
}

/// One open connection's place under the caps, given back when it is dropped.
pub struct ConnectionSlot {
    _total: OwnedSemaphorePermit,
    caps: Arc<ConnectionCaps>,
    client: IpAddr,
}

/// A Warning alert raised at most once per `ALERT_EVERY`, so a flood or a failure that repeats logs
/// one line rather than one per occurrence.
pub(crate) struct ThrottledAlert {
    name: &'static str,
    message: &'static str,
    last: Mutex<Option<Instant>>,
}

impl Drop for ConnectionSlot {
    /// Gives the client's place back, forgetting a client with no connection left.
    fn drop(&mut self) {
        let mut per_client = self.caps.per_client.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(open) = per_client.get_mut(&self.client) {
            *open -= 1;
            if *open == 0 {
                per_client.remove(&self.client);
            }
        }
    }
}

impl StrikeFreeze {
    /// Stops the API admitting client requests, for good.
    pub(crate) fn freeze(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Whether a strike has retired this node's signer.
    pub(crate) fn is_set(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl ApiLimits {
    /// Limits from the `[api]` config, on the monotonic clock.
    pub fn new(cfg: &ApiSection) -> Self {
        Self::with_quota(cfg, per_second, DefaultClock::default())
    }
}

impl<C: Clock + Clone> ApiLimits<C> {
    /// Limits from the `[api]` config on `clock`, each configured rate made a bucket by `quota`.
    pub(crate) fn with_quota(
        cfg: &ApiSection,
        quota: impl Fn(RateLimit) -> Quota + Send + Sync + 'static,
        clock: C,
    ) -> Self {
        let fresh = cfg.fresh_accounts;
        let shared: Arc<dyn Fn(RateLimit) -> Quota + Send + Sync> = Arc::new(quota);
        let quota = &*shared;
        let bursts = cfg.request_bursts;
        Self {
            tier_accounts: TierBuckets::new("tier_account", bursts.account, shared.clone(), clock.clone()),
            tier_session_accounts: TierBuckets::new(
                "tier_session_account",
                bursts.session_key,
                shared.clone(),
                clock.clone(),
            ),
            per_ip: RateLimiter::dashmap_with_clock(quota(cfg.per_ip), clock.clone()),
            per_account: RateLimiter::dashmap_with_clock(quota(cfg.per_account), clock.clone()),
            session_accounts: RateLimiter::dashmap_with_clock(quota(cfg.per_account), clock.clone()),
            initial_accounts: RateLimiter::dashmap_with_clock(budget_quota(&quota, fresh.shared), clock.clone()),
            initial_accounts_full: ThrottledAlert::new("api_initial_budget_full", SHARED_CAP_FULL),
            initial_per_ip: RateLimiter::dashmap_with_clock(budget_quota(&quota, fresh.per_client), clock.clone()),
            paid_declarations: RateLimiter::dashmap_with_clock(budget_quota(&quota, fresh.per_client), clock.clone()),
            paid_per_ip: RateLimiter::dashmap_with_clock(budget_quota(&quota, fresh.per_client), clock.clone()),
            paid_declarations_shared: RateLimiter::dashmap_with_clock(
                budget_quota(&quota, fresh.shared),
                clock.clone(),
            ),
            paid_declarations_full: ThrottledAlert::new("api_paid_declaration_budget_full", SHARED_CAP_FULL),
            per_ip_connections: RateLimiter::dashmap_with_clock(quota(cfg.per_ip_connections), clock),
            subscribers: Arc::new(Semaphore::new(cfg.max_subscribers.get())),
            subscribers_full: ThrottledAlert::new("api_subscribers_full", SHARED_CAP_FULL),
            read_timeout: cfg.read_timeout,
            send_timeout: cfg.send_timeout,
            max_body_bytes: cfg.max_body_bytes.get(),
            quote_interval: cfg.quote_interval,
            quote_max_markets: cfg.quote_max_markets.get(),
            quote_reads: Arc::new(Semaphore::new(QUOTE_READS_IN_FLIGHT)),
            allowed_origins: cfg.allowed_origins.iter().cloned().collect(),
            request_seconds: Histogram::new(LATENCY_BUCKETS),
            frozen: false,
            struck: StrikeFreeze::default(),
            stream_seconds: Histogram::new(LATENCY_BUCKETS),
        }
    }

    /// These limits, timing each signed request they admit and each live message a stream subscriber
    /// is sent into the node's registered histograms, in place of ones no registry exports.
    pub fn with_timing(self, latency: &LatencyMetrics) -> Self {
        Self { request_seconds: latency.request.clone(), stream_seconds: latency.stream_lag.clone(), ..self }
    }

    /// These limits, admitting no client request while `frozen` (`run --frozen`).
    pub fn frozen(self, frozen: bool) -> Self {
        Self { frozen, ..self }
    }

    /// These limits, admitting no client request once `struck` is set.
    pub(crate) fn struck(self, struck: StrikeFreeze) -> Self {
        Self { struck, ..self }
    }

    /// The histogram each live message's time from its stamp to its send to a subscriber goes in.
    pub(crate) fn stream_seconds(&self) -> Histogram {
        self.stream_seconds.clone()
    }

    /// The permits a connection takes for each quote read it queues at the sequencer.
    pub(crate) fn quote_reads(&self) -> Arc<Semaphore> {
        self.quote_reads.clone()
    }

    /// Whether any browser origin is allowed.
    pub(crate) fn has_allowed_origins(&self) -> bool {
        !self.allowed_origins.is_empty()
    }

    /// Whether `origin` is one `api.allowed_origins` lists, exactly.
    pub(crate) fn origin_allowed(&self, origin: &str) -> bool {
        self.allowed_origins.contains(origin)
    }

    /// Counts one new connection from `ip`, before its TLS handshake.
    /// Error cases:
    /// - the client is over its connection rate
    pub fn check_connection(&self, ip: IpAddr) -> Result<(), ApiError> {
        check(&self.per_ip_connections, &client_key(ip), "connection")
    }

    /// Counts one request from `ip`.
    /// Error cases:
    /// - the client is over its rate: `RateLimited`, with the wait until it may send again
    pub fn check_ip(&self, ip: IpAddr) -> Result<(), ApiError> {
        check(&self.per_ip, &client_key(ip), "ip")
    }

    /// Counts one request that acts for `account`.
    /// Error cases:
    /// - the account is over its rate: `RateLimited`, with the wait until it may act again
    pub fn check_account(&self, account: AccountId) -> Result<(), ApiError> {
        check(&self.per_account, &account, "account")
    }

    /// Counts one request that acts for `account`, whose tier names `limit` as its request rate:
    /// against the account's bucket at that rate, or with no `limit` as `check_account` does.
    /// Error cases:
    /// - the account is over its rate: `TierLimited` naming the tier and its rate, or `RateLimited`
    ///   without a `limit`, with the wait until it may act again
    pub fn check_account_at(&self, account: AccountId, limit: Option<RequestLimit>) -> Result<(), ApiError> {
        match limit {
            Some(limit) => self.tier_accounts.check(account, limit),
            None => self.check_account(account),
        }
    }

    /// `check_account_at` for a session-key request, against the account's session bucket.
    /// Error cases:
    /// - as `check_account_at`
    pub(crate) fn check_session_account_at(
        &self,
        account: AccountId,
        limit: Option<RequestLimit>,
    ) -> Result<(), ApiError> {
        match limit {
            Some(limit) => self.tier_session_accounts.check(account, limit),
            None => self.check_session_account(account),
        }
    }

    /// Counts one session-key request acting for `account`, whatever key signed it, against the
    /// account's session bucket.
    /// Error cases:
    /// - the account's session keys are over their rate: `RateLimited`, with the wait until one
    ///   may act again
    pub(crate) fn check_session_account(&self, account: AccountId) -> Result<(), ApiError> {
        check(&self.session_accounts, &account, "session_account")
    }

    /// Counts one declaration or session-key request from a never-credited account: first against
    /// its client's share, so no one client can take the whole budget, then against the budget all
    /// clients share, so fresh signing keys cannot multiply it. These are the requests a wallet can
    /// put in the public log for free, so an exhausted shared budget raises `api_initial_budget_full`:
    /// every new wallet is refused while it lasts.
    /// Error cases:
    /// - the client is over its share, or the shared budget is exhausted: `SetupLimited`
    pub(crate) fn check_initial_account(&self, ip: Option<IpAddr>) -> Result<(), ApiError> {
        if let Some(ip) = ip {
            setup_limited(check(&self.initial_per_ip, &client_key(ip), "initial_ip"))?;
        }
        setup_limited(check(&self.initial_accounts, &(), "initial_account"))
            .inspect_err(|_| self.initial_accounts_full.raise(&"fresh-account admissions"))
    }

    /// Counts one declaration from a never-credited account with a pending deposit, which has paid:
    /// it takes nothing from the unpaid budgets. The account is held to the client share's rate, so a
    /// declaration the engine keeps refusing cannot be repeated freely, its client `ip` to the same
    /// rate for all its paid wallets, and all paid declarations to a budget of their own at the shared
    /// rate, so no one client and no crowd of paid wallets takes it all. A refusal spends the tokens of
    /// the buckets checked before the one that refused. An exhausted paid budget raises
    /// `api_paid_declaration_budget_full`.
    /// Error cases:
    /// - the account or its client is over its rate, or the paid budget is exhausted: `SetupLimited`
    pub(crate) fn check_paid_declaration(&self, account: AccountId, ip: Option<IpAddr>) -> Result<(), ApiError> {
        setup_limited(check(&self.paid_declarations, &account, "paid_declaration"))?;
        if let Some(ip) = ip {
            setup_limited(check(&self.paid_per_ip, &client_key(ip), "paid_declaration_ip"))?;
        }
        setup_limited(check(&self.paid_declarations_shared, &(), "paid_declaration_shared"))
            .inspect_err(|_| self.paid_declarations_full.raise(&"paid declarations"))
    }

    /// A place for one more stream subscriber, held until it disconnects.
    /// Error cases:
    /// - every place is taken: `TooManySubscribers`
    pub fn subscribe(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        self.subscribers.clone().try_acquire_owned().map_err(|_| {
            self.subscribers_full.raise(&"stream subscribers");
            ApiError::TooManySubscribers
        })
    }

    /// Forgets clients and accounts whose buckets have refilled; they start full when they return.
    fn retain_recent(&self) {
        self.per_ip.retain_recent();
        self.initial_per_ip.retain_recent();
        self.paid_declarations.retain_recent();
        self.paid_per_ip.retain_recent();
        self.session_accounts.retain_recent();
        self.tier_accounts.retain_recent();
        self.tier_session_accounts.retain_recent();
        self.per_account.retain_recent();
        self.per_ip_connections.retain_recent();
    }
}

impl ConnectionCaps {
    /// Caps of `max_total` open connections, and `max_per_client` from one client.
    pub fn new(max_total: usize, max_per_client: usize) -> Arc<Self> {
        Arc::new(Self {
            total: Arc::new(Semaphore::new(max_total)),
            per_client: Mutex::new(HashMap::new()),
            max_per_client,
            full: ThrottledAlert::new("api_connections_full", SHARED_CAP_FULL),
        })
    }

    /// A place for a new connection from `ip`, or `None` when either cap is reached.
    pub fn admit(self: &Arc<Self>, ip: IpAddr) -> Option<ConnectionSlot> {
        let total = self.admit_total()?;
        self.claim(total, ip)
    }

    /// A place under the total cap alone, for a connection whose client is not yet known, or `None`
    /// when it is reached.
    pub fn admit_total(&self) -> Option<OwnedSemaphorePermit> {
        let Ok(total) = self.total.clone().try_acquire_owned() else {
            self.full.raise(&"connections");
            return None;
        };
        Some(total)
    }

    /// Counts a connection holding `total` against its client `ip`, or `None` when the client is at
    /// its cap.
    pub fn claim(self: &Arc<Self>, total: OwnedSemaphorePermit, ip: IpAddr) -> Option<ConnectionSlot> {
        let client = client_key(ip);
        let mut per_client = self.per_client.lock().unwrap_or_else(PoisonError::into_inner);
        let open = per_client.entry(client).or_default();
        if *open >= self.max_per_client {
            debug!("connection refused: client at its connection cap");
            return None;
        }
        *open += 1;
        Some(ConnectionSlot { _total: total, caps: self.clone(), client })
    }
}

impl ThrottledAlert {
    /// An alert named `name` that logs `message`, not yet raised.
    pub(crate) fn new(name: &'static str, message: &'static str) -> Self {
        Self { name, message, last: Mutex::new(None) }
    }

    /// Raises the alert with `detail`, unless it was raised within `ALERT_EVERY`.
    pub(crate) fn raise(&self, detail: &dyn Display) {
        if self.due(Instant::now()) {
            warn!(alert = self.name, "{}: {detail}", self.message);
        }
    }

    /// Whether a refusal at `now` raises the alert, recording `now` when it does.
    pub(crate) fn due(&self, now: Instant) -> bool {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        let due = last.is_none_or(|at| now.saturating_duration_since(at) >= ALERT_EVERY);
        if due {
            *last = Some(now);
        }
        due
    }
}

/// Refuses a request with 429 when its client is over its rate, and times each signed request it
/// admits to its reply.
pub async fn limit_client(
    State(limits): State<Arc<ApiLimits>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    match limits.check_ip(peer.ip()) {
        // Every POST and DELETE carries a signature: the time to its reply is what a trader waits.
        Ok(()) if matches!(*req.method(), Method::POST | Method::DELETE) => {
            let admitted = Instant::now();
            let response = next.run(req).await;
            limits.request_seconds.observe(admitted.elapsed().as_secs_f64());
            response
        }
        Ok(()) => next.run(req).await,
        Err(e) => e.into_response(),
    }
}

/// Reads the whole request body before the handler runs: within the read timeout, so a client that
/// stalls mid-body cannot hold its connection (408), and up to `max_body_bytes` (413).
pub async fn read_body(State(limits): State<Arc<ApiLimits>>, req: Request, next: Next) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = match timeout(limits.read_timeout, to_bytes(body, limits.max_body_bytes)).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(e)) if e.source().is_some_and(|e| e.is::<LengthLimitError>()) => {
            return ApiError::BodyTooLarge.into_response();
        }
        Ok(Err(_)) => return ApiError::BadRequest("unreadable request body".into()).into_response(),
        Err(_) => return ApiError::BodyTimeout.into_response(),
    };
    next.run(Request::from_parts(parts, Body::from(bytes))).await
}

/// Forgets refilled buckets every `RETAIN_EVERY`, so the limiters hold recent clients and accounts,
/// not every one ever seen.
/// Error cases:
/// - none; it runs until the node stops
pub async fn run_retain(limits: Arc<ApiLimits>) -> anyhow::Result<()> {
    let mut ticks = interval(RETAIN_EVERY);
    loop {
        ticks.tick().await;
        limits.retain_recent();
    }
}

/// The address a client is counted under: IPv4 as is, also when mapped into IPv6, and IPv6 by its
/// /64.
pub(crate) fn client_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & !u128::from(u64::MAX))),
        v4 => v4,
    }
}

/// The bucket `budget` names, counted per minute: the bucket `quota` makes of the same count per
/// second, refilled sixty times slower. A bucket with no refill interval, which never runs out, is left as it is.
fn budget_quota(quota: &impl Fn(RateLimit) -> Quota, budget: Budget) -> Quota {
    let per_second = quota(RateLimit { per_second: budget.per_minute, burst: budget.burst });
    Quota::with_period(per_second.replenish_interval() * 60).map_or(per_second, |slow| slow.allow_burst(budget.burst))
}

/// Answers a fresh-account refusal as `SetupLimited`, so the client is told to try again later
/// rather than that it sent too many requests.
fn setup_limited(checked: Result<(), ApiError>) -> Result<(), ApiError> {
    checked.map_err(|e| match e {
        ApiError::RateLimited(wait) => ApiError::SetupLimited(wait),
        other => other,
    })
}

/// A bucket of `burst` requests, refilled at `per_second`.
fn per_second(limit: RateLimit) -> Quota {
    Quota::per_second(limit.per_second).allow_burst(limit.burst)
}

/// Takes one request from `key`'s bucket in `limiter`, which `limit` names in the log.
/// Error cases:
/// - the bucket is empty: `RateLimited`, with the wait until it holds a request again
fn check<K: Hash + Eq + Clone, C: Clock>(
    limiter: &KeyedLimiter<K, C>,
    key: &K,
    limit: &'static str,
) -> Result<(), ApiError> {
    limiter.check_key(key).map_err(|not_until| {
        debug!(limit, "refused: rate limited");
        ApiError::RateLimited(not_until.wait_time_from(limiter.clock().now()))
    })
}

#[cfg(test)]
mod tests;
