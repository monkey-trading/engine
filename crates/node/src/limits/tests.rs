//! The limiters' buckets, the connection and subscriber caps, the tier buckets, and the alert
//! throttle.

use super::*;
use crate::config::{FreshAccountBudgets, RequestBursts};
use std::net::Ipv4Addr;
use std::num::{NonZeroU32, NonZeroUsize};

use governor::clock::FakeRelativeClock;

#[test]
fn a_client_over_its_burst_waits_for_the_refill() {
    let clock = FakeRelativeClock::default();
    let limits = ApiLimits::with_quota(&section(2, 3), per_second, clock.clone());
    let ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7));
    for _ in 0..3 {
        limits.check_ip(ip).unwrap();
    }
    let Err(ApiError::RateLimited(wait)) = limits.check_ip(ip) else { panic!("a fourth request in a burst of 3") };
    assert_eq!(wait, Duration::from_millis(500));
    // Another client has its own bucket.
    limits.check_ip(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 8))).unwrap();

    clock.advance(Duration::from_millis(499));
    assert!(limits.check_ip(ip).is_err());
    clock.advance(Duration::from_millis(1));
    limits.check_ip(ip).unwrap();
    assert!(limits.check_ip(ip).is_err());
}

#[test]
fn one_client_takes_only_its_share_of_the_fresh_account_budget_all_clients_share() {
    let clock = FakeRelativeClock::default();
    let mut cfg = section(1, 3);
    cfg.fresh_accounts.shared = budget(60, 3);
    cfg.fresh_accounts.per_client = budget(60, 1);
    let limits = ApiLimits::with_quota(&cfg, per_second, clock.clone());
    let client = |n| Some(IpAddr::from(Ipv4Addr::new(203, 0, 113, n)));
    limits.check_initial_account(client(1)).unwrap();
    // Over its share, a client's fresh keys spend none of the shared budget.
    for _ in 0..3 {
        assert!(matches!(limits.check_initial_account(client(1)), Err(ApiError::SetupLimited(_))));
    }
    limits.check_initial_account(client(2)).unwrap();
    limits.check_initial_account(client(3)).unwrap();
    assert!(matches!(limits.check_initial_account(client(4)), Err(ApiError::SetupLimited(_))));
    assert!(matches!(limits.check_initial_account(None), Err(ApiError::SetupLimited(_))));
    clock.advance(Duration::from_secs(1));
    limits.check_initial_account(client(1)).unwrap();
    assert!(matches!(limits.check_initial_account(client(4)), Err(ApiError::SetupLimited(_))));
}

#[test]
fn a_fresh_account_budget_counted_by_the_minute_refills_one_token_per_period() {
    let clock = FakeRelativeClock::default();
    let mut cfg = section(1, 3);
    cfg.fresh_accounts.shared = budget(60, 2);
    cfg.fresh_accounts.per_client = budget(12, 1);
    let limits = ApiLimits::with_quota(&cfg, per_second, clock.clone());
    let client = Some(IpAddr::from(Ipv4Addr::new(203, 0, 113, 1)));
    limits.check_initial_account(client).unwrap();
    // Twelve a minute is a token every five seconds: a client's share can go below one a second.
    let Err(ApiError::SetupLimited(wait)) = limits.check_initial_account(client) else { panic!("over its share") };
    // The second's twelfth is truncated to the nanosecond before it is scaled, so the wait is within a microsecond of 5s.
    assert!(Duration::from_secs(5).abs_diff(wait) < Duration::from_micros(1), "{wait:?}");
    clock.advance(Duration::from_millis(4999));
    assert!(limits.check_initial_account(client).is_err());
    clock.advance(Duration::from_millis(1));
    limits.check_initial_account(client).unwrap();
}

#[test]
fn a_paid_declaration_takes_nothing_from_the_unpaid_budgets_and_is_held_to_its_account_and_client() {
    let mut cfg = section(1, 3);
    cfg.fresh_accounts.shared = budget(60, 5);
    cfg.fresh_accounts.per_client = budget(60, 2);
    let limits = ApiLimits::with_quota(&cfg, per_second, FakeRelativeClock::default());
    let (paid, other, third) = (AccountId([1; 20]), AccountId([2; 20]), AccountId([3; 20]));
    for _ in 0..2 {
        limits.check_paid_declaration(paid, client(1)).unwrap();
    }
    // The account's bucket is out: its next attempt comes from a fresh client, with the paid
    // budget still holding, so only the account's rate can refuse it.
    assert!(matches!(limits.check_paid_declaration(paid, client(3)), Err(ApiError::SetupLimited(_))), "per account");
    assert!(limits.paid_declarations_full.due(Instant::now()), "an account's own refusal is not the paid budget's");
    // Another account from the same client has its own bucket, but the client's paid share is out.
    limits.check_paid_declaration(other, client(2)).unwrap();
    limits.check_paid_declaration(third, client(2)).unwrap();
    assert!(matches!(limits.check_paid_declaration(AccountId([4; 20]), client(2)), Err(ApiError::SetupLimited(_))));
    // The unpaid shared budget and the client's unpaid share are whole.
    limits.check_initial_account(client(1)).unwrap();
    limits.check_initial_account(client(1)).unwrap();
}

#[test]
fn all_paid_declarations_share_a_budget_and_its_alert_is_raised_once_per_episode() {
    let mut cfg = section(1, 3);
    cfg.fresh_accounts.shared = budget(60, 2);
    cfg.fresh_accounts.per_client = budget(60, 1);
    let limits = ApiLimits::with_quota(&cfg, per_second, FakeRelativeClock::default());
    limits.check_paid_declaration(AccountId([1; 20]), client(1)).unwrap();
    limits.check_paid_declaration(AccountId([2; 20]), client(2)).unwrap();
    // A third account from a third client has its own buckets, but the paid budget is out.
    let refused = |n: u8| limits.check_paid_declaration(AccountId([n; 20]), client(n));
    assert!(matches!(refused(3), Err(ApiError::SetupLimited(_))));
    assert!(!limits.paid_declarations_full.due(Instant::now()), "the refusal raised the alert");
    // The refusal spent no unpaid budget.
    limits.check_initial_account(client(1)).unwrap();
}

fn client(n: u8) -> Option<IpAddr> {
    Some(IpAddr::from(Ipv4Addr::new(203, 0, 113, n)))
}

#[test]
fn accounts_have_their_own_buckets() {
    let limits = ApiLimits::with_quota(&section(1, 1), per_second, FakeRelativeClock::default());
    let (a, b) = (AccountId([1; 20]), AccountId([2; 20]));
    limits.check_account(a).unwrap();
    assert!(matches!(limits.check_account(a), Err(ApiError::RateLimited(_))));
    limits.check_account(b).unwrap();
    // The per-account bucket is separate from the client's.
    limits.check_ip(IpAddr::V4(Ipv4Addr::LOCALHOST)).unwrap();
}

#[test]
fn connections_and_requests_have_separate_buckets() {
    let limits = ApiLimits::with_quota(&section(1, 1), per_second, FakeRelativeClock::default());
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    limits.check_connection(ip).unwrap();
    assert!(matches!(limits.check_connection(ip), Err(ApiError::RateLimited(_))));
    limits.check_ip(ip).unwrap();
}

#[test]
fn refilled_buckets_are_forgotten() {
    let clock = FakeRelativeClock::default();
    let limits = ApiLimits::with_quota(&section(10, 10), per_second, clock.clone());
    limits.check_ip(IpAddr::V4(Ipv4Addr::LOCALHOST)).unwrap();
    limits.check_account(AccountId([1; 20])).unwrap();
    limits.check_connection(IpAddr::V4(Ipv4Addr::LOCALHOST)).unwrap();
    limits.check_paid_declaration(AccountId([2; 20]), client(2)).unwrap();
    let held = |l: &ApiLimits<_>| {
        (
            l.per_ip.len(),
            l.per_account.len(),
            l.per_ip_connections.len(),
            l.paid_declarations.len(),
            l.paid_per_ip.len(),
        )
    };
    limits.retain_recent();
    assert_eq!(held(&limits), (1, 1, 1, 1, 1));
    // A bucket is forgotten once it would be full again: a burst of ten at 10 a second in 1s, and at
    // 10 a minute in 60s, so the paid buckets outlast the others.
    clock.advance(Duration::from_secs(1));
    limits.retain_recent();
    assert_eq!(held(&limits), (0, 0, 0, 1, 1));
    clock.advance(Duration::from_secs(59));
    limits.retain_recent();
    assert_eq!(held(&limits), (0, 0, 0, 0, 0));
}

#[test]
fn one_ipv6_64_shares_its_buckets_and_connection_places() {
    let limits = ApiLimits::with_quota(&section(1, 1), per_second, FakeRelativeClock::default());
    let (a, b) = ("2001:db8:1:2::a".parse().unwrap(), "2001:db8:1:2::b".parse().unwrap());
    limits.check_ip(a).unwrap();
    assert!(limits.check_ip(b).is_err(), "a request from the same /64");
    limits.check_connection(a).unwrap();
    assert!(limits.check_connection(b).is_err(), "a connection from the same /64");

    let caps = ConnectionCaps::new(4, 1);
    let _slot = caps.admit(a).unwrap();
    assert!(caps.admit(b).is_none(), "a place for the same /64");
    assert!(caps.admit("2001:db8:1:3::a".parse().unwrap()).is_some(), "another /64");
}

#[test]
fn subscribers_are_capped_until_one_leaves() {
    let limits = ApiLimits::with_quota(&section(1, 1), per_second, FakeRelativeClock::default());
    let first = limits.subscribe().unwrap();
    let _second = limits.subscribe().unwrap();
    assert!(matches!(limits.subscribe(), Err(ApiError::TooManySubscribers)));
    drop(first);
    let _third = limits.subscribe().unwrap();
}

#[test]
fn ipv6_clients_count_by_their_64_and_mapped_ipv4_as_ipv4() {
    let ip = |s: &str| s.parse::<IpAddr>().unwrap();
    assert_eq!(client_key(ip("2001:db8:1:2:aaaa::1")), client_key(ip("2001:db8:1:2:ffff::9")));
    assert_eq!(client_key(ip("2001:db8:1:2:aaaa::1")), ip("2001:db8:1:2::"));
    assert_ne!(client_key(ip("2001:db8:1:2::1")), client_key(ip("2001:db8:1:3::1")));
    assert_eq!(client_key(ip("::ffff:203.0.113.7")), ip("203.0.113.7"));
    assert_eq!(client_key(ip("203.0.113.7")), ip("203.0.113.7"));
}

#[test]
fn connections_are_capped_per_client_and_in_total() {
    let caps = ConnectionCaps::new(3, 2);
    let (a, b) = (IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7)), IpAddr::V4(Ipv4Addr::new(203, 0, 113, 8)));
    let a1 = caps.admit(a).unwrap();
    let _a2 = caps.admit(a).unwrap();
    assert!(caps.admit(a).is_none(), "a third connection from one client");
    let _b1 = caps.admit(b).unwrap();
    assert!(caps.admit(b).is_none(), "a fourth connection in total");

    // Closing one gives its place back.
    drop(a1);
    let _b2 = caps.admit(b).unwrap();
    assert!(caps.admit(a).is_none(), "the total is full again");
}

#[test]
fn an_alert_is_raised_once_a_minute() {
    let alert = ThrottledAlert::new("test", "test");
    let start = Instant::now();
    assert!(alert.due(start));
    assert!(!alert.due(start + Duration::from_secs(59)));
    assert!(alert.due(start + ALERT_EVERY));
    assert!(!alert.due(start + ALERT_EVERY + Duration::from_secs(1)));
}

#[test]
fn a_client_with_no_connection_left_is_forgotten() {
    let caps = ConnectionCaps::new(4, 4);
    let slot = caps.admit(IpAddr::V4(Ipv4Addr::LOCALHOST)).unwrap();
    assert_eq!(caps.per_client.lock().unwrap().len(), 1);
    drop(slot);
    assert!(caps.per_client.lock().unwrap().is_empty());
}

#[test]
fn a_credited_account_is_held_to_its_tiers_rate_and_the_burst_of_seconds_the_config_names() {
    let clock = FakeRelativeClock::default();
    let limits = ApiLimits::with_quota(&section(1, 1), per_second, clock.clone());
    let account = AccountId([7; 20]);
    let tier_one = Some(RequestLimit { tier: 1, per_second: 5 });
    // Two seconds of 5 a second: 10 at once.
    for _ in 0..10 {
        limits.check_account_at(account, tier_one).unwrap();
    }
    let Err(ApiError::TierLimited { wait, tier, per_second }) = limits.check_account_at(account, tier_one) else {
        panic!("an eleventh request in a burst of 10")
    };
    assert_eq!((wait, tier, per_second), (Duration::from_millis(200), 1, 5));
    clock.advance(Duration::from_millis(199));
    assert!(limits.check_account_at(account, tier_one).is_err());
    clock.advance(Duration::from_millis(1));
    limits.check_account_at(account, tier_one).unwrap();
    assert!(limits.check_account_at(account, tier_one).is_err());
    // The tier-less bucket, `api.per_account` at 1 with a burst of 1, is a different one.
    limits.check_account_at(account, None).unwrap();
    assert!(matches!(limits.check_account_at(account, None), Err(ApiError::RateLimited(_))));
    // Another account has its own bucket.
    limits.check_account_at(AccountId([8; 20]), tier_one).unwrap();
}

#[test]
fn an_account_at_a_lower_tier_is_counted_at_that_tiers_rate() {
    let clock = FakeRelativeClock::default();
    let limits = ApiLimits::with_quota(&section(1, 1), per_second, clock.clone());
    let account = AccountId([7; 20]);
    let tier_zero = Some(RequestLimit { tier: 0, per_second: 2 });
    for _ in 0..4 {
        limits.check_account_at(account, tier_zero).unwrap();
    }
    let Err(ApiError::TierLimited { wait, tier, per_second }) = limits.check_account_at(account, tier_zero) else {
        panic!("a fifth request in a burst of 4")
    };
    assert_eq!((wait, tier, per_second), (Duration::from_millis(500), 0, 2));
    // At tier 3's 20 a second the same account has a bucket of its own at that rate, full: a tier
    // that rises is not held to the bucket of the one it left.
    let tier_three = Some(RequestLimit { tier: 3, per_second: 20 });
    for _ in 0..40 {
        limits.check_account_at(account, tier_three).unwrap();
    }
    assert!(limits.check_account_at(account, tier_three).is_err());
}

#[test]
fn an_accounts_session_keys_share_a_tier_bucket_apart_from_the_accounts() {
    let limits = ApiLimits::with_quota(&section(1, 1), per_second, FakeRelativeClock::default());
    let account = AccountId([7; 20]);
    let tier_zero = Some(RequestLimit { tier: 0, per_second: 2 });
    // Three seconds of 2 a second for the keys together, and two for the account's own.
    for _ in 0..6 {
        limits.check_session_account_at(account, tier_zero).unwrap();
    }
    assert!(matches!(limits.check_session_account_at(account, tier_zero), Err(ApiError::TierLimited { .. })));
    for _ in 0..4 {
        limits.check_account_at(account, tier_zero).unwrap();
    }
    assert!(matches!(limits.check_account_at(account, tier_zero), Err(ApiError::TierLimited { .. })));
    // With no tier rate, the session bucket is `api.per_account`'s: a burst of 1.
    limits.check_session_account_at(AccountId([8; 20]), None).unwrap();
    assert!(matches!(limits.check_session_account_at(AccountId([8; 20]), None), Err(ApiError::RateLimited(_))));
}

#[test]
fn a_tier_bucket_that_has_refilled_is_forgotten() {
    let clock = FakeRelativeClock::default();
    let limits = ApiLimits::with_quota(&section(1, 1), per_second, clock.clone());
    let tier_zero = Some(RequestLimit { tier: 0, per_second: 2 });
    limits.check_account_at(AccountId([7; 20]), tier_zero).unwrap();
    let limiter = || limits.tier_accounts.by_rate[1].get().expect("made on first use");
    assert_eq!(limiter().len(), 1);
    clock.advance(Duration::from_secs(1));
    limits.retain_recent();
    assert_eq!(limiter().len(), 0);
}

#[tokio::test]
async fn a_tier_limited_request_gets_429_with_the_wait_and_names_its_tier_and_rate() {
    let response = ApiError::TierLimited { wait: Duration::from_millis(1500), tier: 2, per_second: 10 }.into_response();
    assert_eq!(response.status(), axum::http::StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()[axum::http::header::RETRY_AFTER], "2");
    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body, serde_json::json!({ "error": "rate limited", "tier": 2, "requests_per_second": 10 }));
}

#[tokio::test]
async fn each_signed_request_admitted_is_timed_to_its_reply_and_nothing_else_is() {
    use axum::Router;
    use axum::body::Body;
    use axum::middleware::from_fn_with_state;
    use axum::routing::{delete, get, post};
    use tower::ServiceExt;

    let latency = crate::metrics::LatencyMetrics::default();
    let (seconds, market) = (latency.request.clone(), latency.market_order.clone());
    let limits = Arc::new(ApiLimits::new(&section(1, 5)).with_timing(&latency));
    let marked = || async { (axum::Extension(crate::metrics::latency::TimedMarketOrder), "filled") };
    // A wrapped request is a POST whatever it carries, and the answer to one that carries a read is marked.
    let wrapped_read = || async { (axum::Extension(crate::api::wrapped::WrappedRead), "read, wrapped") };
    let app = Router::new()
        .route("/signed", post(|| async { "replied" }))
        .route("/market", post(marked))
        .route("/revoked", delete(|| async { "revoked" }))
        .route("/read", get(|| async { "read" }))
        .route("/wrapped-read", post(wrapped_read))
        .layer(from_fn_with_state(limits, limit_client));
    let request = |method: &str, path: &str| {
        let mut request = axum::http::Request::builder().method(method).uri(path).body(Body::empty()).unwrap();
        request.extensions_mut().insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 4_000))));
        request
    };
    let requests =
        [("POST", "/signed"), ("POST", "/market"), ("DELETE", "/revoked"), ("GET", "/read"), ("POST", "/wrapped-read")];
    for (method, path) in requests {
        let response = app.clone().oneshot(request(method, path)).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK, "{method} {path}");
    }
    let observed = |histogram| crate::metrics::latency::observed(histogram).0;
    assert_eq!(observed(&seconds), 3, "only the POSTs but the wrapped read, and the DELETE, are signed requests");
    assert_eq!(observed(&market), 1, "only the reply marked as a timed market order is timed as one");
    // The client's burst of 5 is spent: a request rejected for its rate never reaches a reply's timing.
    let refused = app.oneshot(request("POST", "/market")).await.unwrap();
    assert_eq!(refused.status(), axum::http::StatusCode::TOO_MANY_REQUESTS);
    assert_eq!((observed(&seconds), observed(&market)), (3, 1));
}

// ── Helpers ──

fn budget(per_minute: u32, burst: u32) -> Budget {
    Budget { per_minute: NonZeroU32::new(per_minute).unwrap(), burst: NonZeroU32::new(burst).unwrap() }
}

/// An `[api]` section with the same rate per client and per account, and two subscribers.
fn section(per_second: u32, burst: u32) -> ApiSection {
    let rate = RateLimit { per_second: NonZeroU32::new(per_second).unwrap(), burst: NonZeroU32::new(burst).unwrap() };
    ApiSection {
        max_connections: NonZeroUsize::new(8).unwrap(),
        max_connections_per_ip: NonZeroUsize::new(4).unwrap(),
        handshake_timeout: Duration::from_secs(1),
        read_timeout: Duration::from_secs(1),
        max_body_bytes: NonZeroUsize::new(1024).unwrap(),
        per_ip: rate,
        per_account: rate,
        per_ip_connections: rate,
        max_subscribers: NonZeroUsize::new(2).unwrap(),
        send_timeout: Duration::from_secs(1),
        heartbeat_interval: Duration::from_secs(5),
        quote_interval: Duration::from_millis(100),
        quote_max_markets: NonZeroUsize::new(4).unwrap(),
        stats_interval: Duration::from_secs(60),
        stats_light_interval: Duration::from_secs(5),
        operators_interval: Duration::from_secs(60),
        allowed_origins: Vec::new(),
        require_wrapped: false,
        tls: None,
        proxy_protocol: None,
        fresh_accounts: FreshAccountBudgets {
            shared: Budget { per_minute: rate.per_second, burst: rate.burst },
            per_client: Budget { per_minute: rate.per_second, burst: rate.burst },
        },
        request_bursts: RequestBursts {
            account: NonZeroU32::new(2).unwrap(),
            session_key: NonZeroU32::new(3).unwrap(),
        },
    }
}
