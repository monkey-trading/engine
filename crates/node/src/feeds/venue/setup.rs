//! What every venue connection shares: its timing from the config, the TLS client config, and the
//! reconnect loop with its backoff between attempts.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow};
use rustls::{ClientConfig, RootCertStore};
use tokio::time::{Instant, sleep};
use tracing::info;

use crate::config::VenuesSection;
use crate::feeds::venue::VenueFeed;

/// How often a venue task sequences a symbol's latest quote, how it times out and reconnects, and
/// how old a quote may be and still count as the venue quoting.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// The rate a symbol's quotes may be sequenced at: one per interval, with a burst of a few first. A book update
    /// that moves the mid sequences its symbol's quote at once while the budget lasts; past it, updates coalesce to the
    /// newest and wait for the budget to refill, so venue messages a hostile host floods in cannot amplify sequencer
    /// load past this rate. One that repeats the mid waits until the engine's quote is half of `stale_after` or the
    /// market's `max_age_ms` old, whichever is shorter.
    pub interval: Duration,
    /// The deadline for a read: the login, the subscription, and each message after, whatever its
    /// market's hours (but for a venue that may go quiet, once subscribed and while no market it
    /// quotes is open, see `Adapter::may_go_quiet`), or longer for a venue with a slower heartbeat (see `Adapter::read_timeout`).
    pub timeout: Duration,
    pub reconnect_min: Duration,
    pub reconnect_max: Duration,
    pub stale_after: Duration,
    /// How often a connection pings its venue (see `delay`).
    pub ping_interval: Duration,
    /// How far behind a connection's stream may be, by its pings, before what it reads counts as no quote.
    pub max_delay: Duration,
}

impl Timing {
    /// The timing a venue section configures: `min_quote_spacing` is the per-symbol sequencing
    /// pace; the mock feed's tick (`feeds.interval`) never governs venue feeds.
    pub fn for_venues(venues: &VenuesSection) -> Self {
        Timing::new(venues.min_quote_spacing, venues)
    }

    fn new(min_quote_spacing: Duration, venues: &VenuesSection) -> Self {
        Timing {
            interval: min_quote_spacing,
            timeout: venues.timeout,
            reconnect_min: venues.reconnect_min,
            reconnect_max: venues.reconnect_max,
            stale_after: venues.stale_after,
            ping_interval: venues.ping_interval,
            max_delay: venues.max_delay,
        }
    }
}

impl VenueFeed {
    /// Connects and relays until the connection fails, then retries: at once after a connection that
    /// sequenced fresh quotes of its own, though never within `timing.reconnect_min` of its attempt,
    /// else after a backoff that doubles while attempts sequence none (see `next_attempt`). A drop while
    /// the feed holds its quotes back (see `live`) is no outage: it is logged and raises no alert. The
    /// switch's being set cuts its wait short, and the backoff starts again from the first attempt the
    /// feed makes live, as a cold feed's does.
    /// Error cases:
    /// - the sequencer has gone away
    pub(super) async fn run(mut self) -> anyhow::Result<()> {
        let mut backoff = self.timing.reconnect_min;
        self.publish_status();
        loop {
            (self.quoted, self.sent_own) = (false, false);
            let (attempted, held) = (Instant::now(), !self.live());
            let Err(error) = self.relay().await;
            self.report.up = false;
            self.settle().await;
            if self.tx.is_closed() {
                // The supervisor logs what the task returns, so it is redacted as a log line is.
                return Err(anyhow!(self.redact(&format!("{error:#}"))).context("sequencer gone"));
            }
            // Healthy only on its own quotes: the engine's fresh quote may be a sibling's.
            let healthy = self.quoted && self.sent_own;
            // An attempt the feed began held back builds no backoff into its live ones.
            let from = if held && self.live() { self.timing.reconnect_min } else { backoff };
            let (wait, next) = next_attempt(from, healthy, attempted.elapsed(), &self.timing);
            if self.live() {
                self.dropped(&error, wait);
                self.publish_status();
                sleep(wait).await;
            } else {
                let (venue, feed) = (self.conn.venue.name(), self.conn.url.as_str());
                let error = self.redact(&format!("{error:#}"));
                info!(venue, feed, retry_in = ?wait, "a venue connection held back before its node runs dropped: {error}");
                self.publish_status();
                if self.wait_unless_live(wait).await {
                    backoff = self.timing.reconnect_min;
                    continue;
                }
            }
            backoff = next;
        }
    }
}

/// The TLS client config every venue connection shares: the node's provider, which offers the
/// X25519MLKEM768 hybrid key exchange first and a classical one to a venue without it (see
/// `tls::provider`), and Mozilla's roots compiled into the binary, so the host's certificate store is
/// never trusted.
///
/// TODO: revocation is not checked, so a host holding a revoked venue key could pose as the venue.
/// Certificate validity is judged by the guest's wall clock, which trusted time sets once its first
/// sample comes (`trusted_time::DisciplinedClock`), so before that an expired key could pass too.
/// Error cases:
/// - the provider supports none of the safe default protocol versions
pub fn tls_config() -> anyhow::Result<Arc<ClientConfig>> {
    let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let config = ClientConfig::builder_with_provider(crate::tls::provider())
        .with_safe_default_protocol_versions()
        .context("TLS protocol versions")?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// The wait before the next connection attempt, and the backoff after that, for a connection
/// attempted `lived` ago. A `healthy` connection, one that sequenced fresh quotes of its own, ran
/// until it dropped, so it reconnects as soon as `reconnect_min` has passed since it was attempted,
/// at once after any but a brief one, and the backoff starts again at `reconnect_min`. One that
/// sequenced none failed: it waits `backoff`, and the next failure doubles it up to
/// `reconnect_max`. So the backoff applies from the second failure in a row, and attempts never
/// start closer than `reconnect_min` apart, however a venue refuses or drops them.
pub(super) fn next_attempt(backoff: Duration, healthy: bool, lived: Duration, timing: &Timing) -> (Duration, Duration) {
    if healthy {
        return (timing.reconnect_min.saturating_sub(lived), timing.reconnect_min);
    }
    (backoff, next_backoff(backoff, timing.reconnect_max))
}

/// The delay after `current`: double it, capped at `max`.
pub(super) fn next_backoff(current: Duration, max: Duration) -> Duration {
    current.saturating_mul(2).min(max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn venue_connections_offer_the_hybrid_group_first_and_classical_ones_after() {
        let config = tls_config().expect("a config");
        let groups: Vec<_> = config.crypto_provider().kx_groups.iter().map(|group| group.name()).collect();
        assert_eq!(groups.first(), Some(&rustls::NamedGroup::X25519MLKEM768));
        assert!(groups.contains(&rustls::NamedGroup::X25519), "a venue without ML-KEM still connects");
    }
}
