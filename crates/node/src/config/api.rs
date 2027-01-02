//! The `[api]` section: limits on the public API and the cadence of the stats scans behind it.

use std::num::{NonZeroU32, NonZeroUsize};
use std::time::Duration;

use anyhow::bail;
use serde::Deserialize;

use super::api_defaults::{
    default_heartbeat_interval, default_operators_interval, default_quote_interval, default_quote_max_markets,
};
use super::stats::{default_stats_interval, default_stats_light_interval};
use super::{ApiTlsSection, FreshAccountBudgets, ProxyProtocolSection, RequestBursts};

/// The most markets one quote subscription may name in a production build, the default: each market a
/// subscriber names adds to every read it makes on the sequencer's thread.
const PRODUCTION_QUOTE_MAX_MARKETS: usize = 4;

/// Limits on the public API. A client is its socket peer IP, or the address a trusted proxy's PROXY
/// protocol header names, with an IPv6 client counted by its /64; forwarding headers are ignored
/// because the host could forge them.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiSection {
    /// Open connections, in total and from one client; one over either is closed unread. Keep the
    /// total below the process's open-file limit, or accepts fail before the cap is reached.
    pub max_connections: NonZeroUsize,
    pub max_connections_per_ip: NonZeroUsize,
    /// A connection that has not finished its TLS handshake by then is closed.
    #[serde(with = "humantime_serde")]
    pub handshake_timeout: Duration,
    /// A client gets this long to send a request's headers, and again its body; a connection idle
    /// this long between requests is closed.
    #[serde(with = "humantime_serde")]
    pub read_timeout: Duration,
    /// Largest request body, which gets 413 when larger, and largest message a stream subscriber
    /// may send, which ends its stream when larger. A benchmark snapshot after a long outage carries
    /// its whole history (up to 16,384 observations), and one refused for size leaves startup
    /// synchronization pending.
    pub max_body_bytes: NonZeroUsize,
    /// Requests from one client, and requests that act for one account; excess requests get 429. From
    /// protocol `V66` a credited account whose volume tier names a request rate is held to that rate
    /// instead (`request_bursts`), and `per_account` holds the rest: accounts never credited, the
    /// operator's requests, payout reissue requests, and tiers that name no rate.
    pub per_ip: RateLimit,
    pub per_account: RateLimit,
    /// New connections from one client; one over it is closed before its TLS handshake. Set it
    /// above `per_ip`, so a client that opens a connection per request gets 429 first.
    pub per_ip_connections: RateLimit,
    /// Open WebSocket stream subscriptions, and the benchmark worker's schedule watches; one more
    /// gets 503.
    pub max_subscribers: NonZeroUsize,
    /// A client that takes longer than this to take a response, or a stream subscriber one
    /// message, is disconnected.
    #[serde(with = "humantime_serde")]
    pub send_timeout: Duration,
    /// A signed stream connection gets a signed heartbeat at least this often, so its client can
    /// tell a quiet log from a held-back one. Each heartbeat is an ML-DSA chain point, which a frame
    /// verifier waits for at most this interval and 2 s, so the interval is from one second to the
    /// 5 s a verifier that does not know it assumes (`engine_wire::MAX_HEARTBEAT_INTERVAL_MS`).
    #[serde(default = "default_heartbeat_interval", with = "humantime_serde")]
    pub heartbeat_interval: Duration,
    /// A signed stream connection that asked for an account's quotes gets them again when one
    /// changes: as soon as the log head moves if its last read was this long ago, and never more often
    /// than this. At least 100 ms.
    #[serde(default = "default_quote_interval", with = "humantime_serde")]
    pub quote_interval: Duration,
    /// Most markets one quote subscription may name. At most four in a production build.
    #[serde(default = "default_quote_max_markets")]
    pub quote_max_markets: NonZeroUsize,
    /// The least sequenced time between two scans of every account for the house's position
    /// figures (`GET /v1/house`, `GET /v1/house/positions`) and the long and short series. At
    /// least one second; 60 seconds by default.
    #[serde(default = "default_stats_interval", with = "humantime_serde")]
    pub stats_interval: Duration,
    /// The least sequenced time between two scans that total only each market's long and short, the
    /// open interest and the open positions, which the House page shows live. Every `stats_interval`
    /// the scan is a full one instead; a value above it leaves only the full scans. At least one
    /// second; five seconds by default.
    #[serde(default = "default_stats_light_interval", with = "humantime_serde")]
    pub stats_light_interval: Duration,
    /// How often `GET /v1/operators` reads the registry through the custody quorum, when
    /// `custody.evm.staking.registry.lens` is set. At least one second; 60 seconds by default.
    #[serde(default = "default_operators_interval", with = "humantime_serde")]
    pub operators_interval: Duration,
    /// Browser origins (`scheme://host[:port]`) that may read the REST API and open the stream. Empty
    /// by default, which sends no CORS headers and refuses a stream upgrade that carries any `Origin`
    /// (a client that sends none still connects). The
    /// operator's `/v1/admin` route is never opened to a browser. A production build takes only
    /// `https` origins.
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// Whether every client request must come wrapped to the enclave's attested encryption key, as `POST
    /// /v1/wrapped`, and every quote subscription wrapped on the stream (`api::wrapped`). It is off by default, so a
    /// client that does not wrap is still served. Either way, the server accepts these unwrapped: the attestation, its
    /// collateral, health, the archive, the stream's opening, the operator's admin route and a member's vouch request.
    #[serde(default)]
    pub require_wrapped: bool,
    /// A public CA certificate for the API's domain; without it the API serves only its
    /// self-signed certificate, which clients trust by pinning the attested key.
    pub tls: Option<ApiTlsSection>,
    /// A pass-through proxy in front of the node, whose PROXY protocol header names each client.
    /// Absent, the client is the socket peer.
    pub proxy_protocol: Option<ProxyProtocolSection>,
    /// What a never-credited account's declaration and session-key requests may add to the log.
    pub fresh_accounts: FreshAccountBudgets,
    /// How many seconds of its tier's request rate each of a credited account's buckets holds at once.
    pub request_bursts: RequestBursts,
}

impl ApiSection {
    /// Refuses a `quote_max_markets` above the production value when `production` is set.
    /// Error cases:
    /// - `production` is set and `quote_max_markets` is above `PRODUCTION_QUOTE_MAX_MARKETS`
    pub(super) fn refuse_dev_quote_markets(&self, production: bool) -> anyhow::Result<()> {
        let markets = self.quote_max_markets.get();
        if production && markets > PRODUCTION_QUOTE_MAX_MARKETS {
            bail!(
                "a production build allows api.quote_max_markets at most {PRODUCTION_QUOTE_MAX_MARKETS}, and the \
                 config sets {markets}"
            );
        }
        Ok(())
    }
}

/// A token bucket: `burst` requests at once, refilled at `per_second`.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateLimit {
    pub per_second: NonZeroU32,
    pub burst: NonZeroU32,
}
