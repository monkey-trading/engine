//! A venue task's alerts: outages, silent and stale symbols, a clock ahead of the host's, and
//! refused messages, each raised once per episode and resolved when it ends. Every alert names its
//! connection (`feed`, the endpoint URL), so the connections of one venue keep their own episodes.

use std::time::Duration;

use engine_core::types::{MarketId, Millis};
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::feeds::venue::VenueFeed;
use crate::feeds::venue::auth::redact;
use crate::feeds::venue::stale::STALE_GRACE;
use crate::throttle::Throttle;

/// How much of a refused message its log line keeps.
const EXCERPT_CHARS: usize = 200;

impl VenueFeed {
    /// Records a fresh quote sequenced for `symbol`, ending any outage or silence it was in. A
    /// recovery restarts every symbol's silence count, since the outage alert covered the gap.
    pub(super) fn delivered(&mut self, symbol: &str) {
        let (venue, feed) = (self.conn.venue.name(), self.conn.url.as_str());
        let now = Instant::now();
        self.quoted = true;
        if self.down {
            self.down = false;
            self.last_quote.values_mut().for_each(|at| *at = now);
            info!(alert_resolved = "venue_feed_down", venue, feed, "venue feed recovered");
        }
        self.last_quote.insert(symbol.to_owned(), now);
        if self.silent.remove(symbol) {
            let market = self.instruments[symbol].market;
            info!(alert_resolved = "venue_symbol_silent", venue, feed, symbol, market, "venue symbol quoting again");
        }
    }

    /// Alerts once for each symbol whose books keep arriving already too old to count when the venue
    /// sent them, across the shorter of `STALE_GRACE` and `timing.timeout` (see `stale`), and once
    /// for each that has gone
    /// `timing.timeout` without a fresh quote sequenced, across reconnects: one the venue accepted
    /// but never publishes, or whose quotes arrive stale or too far ahead of the host clock, or
    /// reach the engine late. An outage already alerted stands for every symbol's silence. A symbol
    /// whose quotes the engine does not accept is neither stale nor silent. That holds whether the
    /// feed holds its quotes back or sends them all the same (`Held::send_held`). A symbol whose market
    /// is closed is neither stale nor silent either. The count of either symbol starts again from the current time.
    /// Returns the symbols to resubscribe now (see `resubscribe`): every one silent or alerted
    /// stale, once one has newly gone silent, stayed silent for `timing.timeout` since the last
    /// attempt or connection, or read stale across the grace since then, and the backoff allows;
    /// none during an outage, whose no-fresh-quote count replaces the connection.
    pub(super) fn check_quoting(&mut self) -> Vec<String> {
        let (venue, feed) = (self.conn.venue.name(), self.conn.url.as_str());
        let now = Instant::now();
        let now_ms = self.now_ms();
        let grace = STALE_GRACE.min(self.timing.timeout);
        let since = self.resubscription.since();
        let mut needed = Vec::new();
        let mut shown = false;
        for (symbol, instrument) in &self.instruments {
            let market = instrument.market;
            if self.is_held(symbol) || self.closed(market, now_ms) {
                self.last_quote.insert(symbol.clone(), now);
                if self.stale.end(symbol) {
                    info!(
                        alert_resolved = "venue_stale",
                        venue, feed, symbol, market, "venue symbol no longer expected to quote"
                    );
                }
                continue;
            }
            if let Some(age_ms) = self.stale.newly_stale(symbol, grace) {
                // The age changes while the venue stays behind, so it is in the message, not the key.
                let age = Duration::from_millis(u64::try_from(age_ms).unwrap_or(u64::MAX));
                warn!(
                    alert = "venue_stale",
                    venue, feed, symbol, market, "venue quotes {age:?} old when sent: too old to count"
                );
            }
            if self.down {
                continue;
            }
            let quiet = self.last_quote.get(symbol).is_some_and(|at| now.duration_since(*at) >= self.timing.timeout);
            let newly_silent = quiet && self.silent.insert(symbol.clone());
            if newly_silent {
                warn!(
                    alert = "venue_symbol_silent",
                    venue, feed, symbol, market, "no fresh quote for {:?}", self.timing.timeout
                );
            }
            let (silent, stale) = (self.silent.contains(symbol), self.stale.alerted(symbol));
            if silent || stale {
                needed.push(symbol.clone());
                // Silent across a whole window of its own count, and since the last attempt or connection.
                let silent_again =
                    silent && quiet && since.is_none_or(|since| now.duration_since(since) >= self.timing.timeout);
                shown |= newly_silent || silent_again || (stale && self.stale.spans(symbol, grace));
            }
        }
        if !self.resubscription.due(&needed, shown, now, &self.timing) {
            return Vec::new();
        }
        // What the resubscription brings is judged afresh.
        self.stale.restart();
        needed
    }

    /// Alerts, at most once per `REALERT_AFTER`, that a quote for `market` is dated `lead_ms` ahead
    /// of the feed's clock, past the `MAX_QUOTE_LEAD_MS` the engine accepts, so it was dropped: the
    /// venue's clock or the node's is wrong. The quotes the engine holds then age out, since
    /// sequenced time keeps monotonic time's pace whatever the clock does (`StampPace`).
    pub(super) fn clock_ahead(&mut self, market: MarketId, lead_ms: Millis) {
        if let Some(suppressed) = self.clock_alerts.ready(Instant::now()) {
            let (venue, feed) = (self.conn.venue.name(), self.conn.url.as_str());
            // The lead and the count change while the clock stays wrong, so they are not alert fields.
            warn!(
                alert = "venue_clock_ahead",
                venue,
                feed,
                market,
                "venue time {lead_ms}ms ahead of the node's clock ({suppressed} more since the last alert)"
            );
        }
    }

    /// Logs a refused message, alerting at most once per `REALERT_AFTER`, with an excerpt of it from
    /// a venue that holds no credential. One that does could echo a credential or token in some
    /// encoding, so its message is named only by its length and a hash that tells messages apart.
    /// The message may have changed a book, so every standing book is forgotten (see `standing`).
    pub(super) fn refuse(&mut self, reason: &str, text: &str) {
        self.standing.clear();
        let (venue, feed) = (self.conn.venue.name(), self.conn.url.as_str());
        let reason = self.redact(reason);
        let Some(suppressed) = self.refusals.ready(Instant::now()) else {
            debug!(venue, feed, reason, "venue message refused");
            return;
        };
        let excerpt: String = if self.credentials.secrets().is_empty() {
            text.chars().take(EXCERPT_CHARS).collect()
        } else {
            format!("a {}-byte message, SHA-256 {}", text.len(), hex::encode(&Sha256::digest(text.as_bytes())[..4]))
        };
        // The reason and excerpt differ from message to message, so the connection alone is the key.
        warn!(
            alert = "venue_message_refused",
            venue, feed, "venue message refused ({suppressed} more since the last alert): {reason}: {excerpt}"
        );
    }

    /// Logs a lost connection. A connection that sequenced fresh quotes is a routine drop; one that
    /// sequenced none starts an outage, alerted once until a fresh quote ends it, and each failed
    /// attempt after says why at most once per `REALERT_AFTER`, with a count of those between.
    pub(super) fn dropped(&mut self, error: &anyhow::Error, retry_in: Duration) {
        let (venue, feed) = (self.conn.venue.name(), self.conn.url.as_str());
        let error = self.redact(&format!("{error:#}"));
        if self.quoted {
            info!(venue, feed, ?retry_in, "venue feed dropped: {error}");
        } else if !self.down {
            self.down = true;
            self.retries = Throttle::default();
            warn!(alert = "venue_feed_down", venue, feed, "venue feed down, retrying in {retry_in:?}: {error}");
        } else if let Some(suppressed) = self.retries.ready(Instant::now()) {
            info!(
                venue,
                feed,
                ?retry_in,
                "venue still down ({suppressed} more failed attempts since the last): {error}"
            );
        } else {
            debug!(venue, feed, ?retry_in, "venue still down: {error}");
        }
    }

    /// `text` with the connection's credentials and tokens replaced.
    pub(super) fn redact(&self, text: &str) -> String {
        redact(text, &self.secrets())
    }
}
