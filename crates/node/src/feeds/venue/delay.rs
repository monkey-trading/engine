//! How far behind a venue's stream can be, on the monotonic clock alone. The host carries the
//! bytes and sets the wall clock, so it can hold a stream back and set its clock back to match, and
//! a venue stamp then looks fresh. It cannot do that to a ping. A TLS stream is ordered and the host
//! cannot forge inside it, so the pong answering a ping sent at `t` arrives only after every frame
//! the venue sent before answering, all of them sent before `t` included. A frame read after that
//! pong was therefore sent after `t`, and is at most `now - t` old whatever the wall clock reads. A
//! frame read while that is over `timing.max_delay` counts as no quote, and a quote read in time
//! carries when it stops being so to the sequencer, since the host can hold that back too.
//!
//! This holds only while the monotonic clock's rate is honest (see `Clock::instant`), and only over
//! TLS, which every venue connection is: over plaintext the host could answer a ping itself. It also
//! needs the venue to write each pong behind every frame it produced before reading the ping, not
//! ahead of frames waiting in its own outgoing queue. Coinbase, Kraken, Bitstamp, Coinbase Exchange
//! and Alpaca were measured to on the feeds read here, and Massive on its forex feed and its futures
//! feed for the contracts read here, though on every futures contract at once, held 9 s behind, it
//! wrote pongs ahead of up to 1.3 s of queued quotes (`docs/security-model.md`), so a quote stamped past a
//! connection's stamp margin before the newest answered ping ends it (see `overtaken`). Massive's stock feed
//! is not measured, nor are TraderMade and CME, which no launch config uses and whose connections a
//! production build refuses (`Venue::pong_order_measured`).

use std::collections::{BTreeMap, VecDeque};
use std::mem::take;
use std::time::Duration;

use anyhow::{Context, bail};
use engine_core::types::Millis;
use tokio::time::{Instant, timeout};
use tracing::{info, warn};

use crate::feeds::venue::VenueFeed;
use crate::feeds::venue::transport::Link;

/// One connection's pings: those unanswered, and when the newest answered one was sent.
#[derive(Debug, Default)]
pub(super) struct DelayProbe {
    next_ping: u64,
    /// Pings sent and not yet answered, oldest first. A ping unanswered for `timing.timeout` ends
    /// the connection, which bounds how many there are.
    unanswered: VecDeque<Ping>,
    newest_answered: Option<Instant>,
    /// The feed's wall clock when the newest answered ping went out (see `behind_answered`).
    newest_answered_ms: Option<Millis>,
    /// When the bound on the age of each symbol's quotes read and not yet sequenced runs out, by
    /// their stamps: at most one a millisecond within `MAX_QUOTE_LEAD_MS` of the host clock.
    not_after: BTreeMap<String, BTreeMap<Millis, std::time::Instant>>,
}

/// A ping, by number, and when it went out: on the monotonic clock, and as the host clock read then.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Ping {
    pub ping: u64,
    pub sent: Instant,
    pub sent_ms: Millis,
}

impl DelayProbe {
    /// Records a ping sent at `now`, when the host clock read `now_ms`, and returns the payload it
    /// carries.
    pub(super) fn sent(&mut self, now: Instant, now_ms: Millis) -> Vec<u8> {
        let ping = self.next_ping;
        self.next_ping += 1;
        self.unanswered.push_back(Ping { ping, sent: now, sent_ms: now_ms });
        ping.to_be_bytes().to_vec()
    }

    /// Takes a pong carrying `payload`. An endpoint may answer only the latest ping it has read
    /// (RFC 6455 §5.5.3), so a pong answers the pings before its own too. One for no ping sent, as
    /// an unsolicited pong is, says nothing of this stream's position and is ignored.
    /// Returns the ping it newly answers; `None` when it answers none not answered before.
    pub(super) fn answered(&mut self, payload: &[u8]) -> Option<Ping> {
        let ping = <[u8; 8]>::try_from(payload).ok().map(u64::from_be_bytes)?;
        let answers = self.unanswered.iter().take_while(|sent| sent.ping <= ping).count();
        if self.unanswered.get(answers.wrapping_sub(1)).is_none_or(|sent| sent.ping != ping) {
            return None;
        }
        let answer = self.unanswered.drain(..answers).next_back()?;
        self.newest_answered = Some(answer.sent);
        self.newest_answered_ms = Some(answer.sent_ms);
        Some(answer)
    }

    /// Whether a quote stamped `ts` is stamped more than `margin` before the newest answered ping
    /// went out, by the feed's wall clock. Read after that ping's pong, an honest venue sent it after
    /// reading the ping, so only a pong written ahead of quotes already queued brings one this old.
    /// False before any ping is answered, when nothing bounds the stream.
    pub(super) fn behind_answered(&self, ts: Millis, margin: Duration) -> bool {
        let margin = Millis::try_from(margin.as_millis()).unwrap_or(Millis::MAX);
        self.newest_answered_ms.is_some_and(|sent| ts < sent.saturating_sub(margin))
    }

    /// When the newest answered ping was sent: a frame read now was sent by the venue after it.
    pub(super) fn newest_answered(&self) -> Option<Instant> {
        self.newest_answered
    }

    /// The number the next ping sent will carry: a frame read now came before every ping numbered
    /// from it.
    pub(super) fn next_ping(&self) -> u64 {
        self.next_ping
    }

    /// How far behind the stream may be at `now`: the age of the newest answered ping. `None`
    /// before any is answered, when nothing bounds it.
    pub(super) fn behind(&self, now: Instant) -> Option<Duration> {
        self.newest_answered.map(|sent| now.saturating_duration_since(sent))
    }

    /// Notes, for `symbol`'s quote stamped `ts` and read now, when the bound on its age runs out:
    /// every frame read after a pong was sent after its ping, so past `max_delay` of the newest
    /// answered ping's send time the quote is too old to sequence. A second quote with that stamp
    /// keeps the first's, the stricter.
    pub(super) fn note_read(&mut self, symbol: &str, ts: Millis, max_delay: Duration) {
        if let Some(sent) = self.newest_answered {
            let not_after = (sent + max_delay).into_std();
            self.not_after.entry(symbol.to_owned()).or_default().entry(ts).or_insert(not_after);
        }
    }

    /// When the bound on the age of `symbol`'s quote stamped `ts` runs out, if one is noted, read
    /// without forgetting it: a quote held for its refresh still carries the bound when it goes.
    /// A quote with none noted is not, unlike `take_not_after`'s, already past one.
    pub(super) fn peek_not_after(&self, symbol: &str, ts: Millis) -> Option<std::time::Instant> {
        self.not_after.get(symbol).and_then(|noted| noted.get(&ts).copied())
    }

    /// Forgets the bounds noted for `symbol`'s quotes stamped before `ts`, keeping that one's: a feed
    /// holding its quotes back (see `live`) keeps only its newest, and takes no bound until it sends.
    pub(super) fn forget_before(&mut self, symbol: &str, ts: Millis) {
        if let Some(noted) = self.not_after.get_mut(symbol) {
            *noted = noted.split_off(&ts);
        }
    }

    /// When the bound on the age of `symbol`'s quote stamped `ts`, taken to sequence, runs out,
    /// forgetting it and any older. A quote with none noted, which a host clock stepping back can
    /// leave waiting behind one taken since, is already past it.
    pub(super) fn take_not_after(&mut self, symbol: &str, ts: Millis) -> std::time::Instant {
        let noted = self.not_after.entry(symbol.to_owned()).or_default();
        let not_after = noted.get(&ts).copied();
        *noted = noted.split_off(&ts.saturating_add(1));
        not_after.unwrap_or_else(std::time::Instant::now)
    }

    /// Takes over the bounds `earlier`, the pings of the connection this one replaces, noted for
    /// quotes not yet sequenced, keeping the stricter of two for one quote.
    pub(super) fn keep_bounds(&mut self, earlier: DelayProbe) {
        for (symbol, noted) in earlier.not_after {
            let kept = self.not_after.entry(symbol).or_default();
            for (ts, not_after) in noted {
                kept.entry(ts).and_modify(|kept| *kept = (*kept).min(not_after)).or_insert(not_after);
            }
        }
    }

    /// How long the oldest unanswered ping has waited at `now`.
    fn waiting(&self, now: Instant) -> Option<Duration> {
        self.unanswered.front().map(|ping| now.saturating_duration_since(ping.sent))
    }
}

impl VenueFeed {
    /// Sends the connection's next ping.
    /// Error cases:
    /// - a ping has gone unanswered for `timing.timeout`
    /// - the ping cannot be sent within `timing.timeout`, or the connection fails
    pub(super) async fn ping(&mut self, link: &mut Link) -> anyhow::Result<()> {
        let now = Instant::now();
        if let Some(waiting) = self.delay.waiting(now)
            && waiting >= self.timing.timeout
        {
            bail!("a ping unanswered for {waiting:?}");
        }
        let payload = self.delay.sent(now, self.now_ms());
        timeout(self.timing.timeout, link.ping(payload)).await.context("ping timed out")?.context("ping")
    }

    /// Takes a pong read from the connection, returning the ping it newly answers (see
    /// `DelayProbe::answered`).
    pub(super) fn pong(&mut self, payload: &[u8]) -> Option<Ping> {
        self.delay.answered(payload)
    }

    /// Whether a frame read now counts: while the stream is within `timing.max_delay`. Frames
    /// refused for `timing.max_delay` alert once, and the next that counts resolves it, so a late
    /// answer honest networks show raises nothing.
    pub(super) fn stream_current(&mut self) -> bool {
        let now = Instant::now();
        let max_delay = self.timing.max_delay;
        let behind = self.delay.behind(now);
        let (venue, feed) = (self.conn.venue.name(), self.conn.url.as_str());
        if behind.is_some_and(|behind| behind <= max_delay) {
            self.refused_since = None;
            if take(&mut self.delayed) {
                info!(alert_resolved = "venue_delayed", venue, feed, "venue stream back within its delay bound");
            }
            return true;
        }
        let refused = now.saturating_duration_since(*self.refused_since.get_or_insert(now));
        if refused >= max_delay && !self.delayed {
            self.delayed = true;
            // How far behind changes while the delay lasts, so it is in the message, not the key.
            let behind = behind.map_or("no ping answered".to_owned(), |behind| format!("{behind:?} behind"));
            warn!(
                alert = "venue_delayed",
                venue, feed, "venue stream past its {max_delay:?} delay bound ({behind}): its quotes do not count"
            );
        }
        false
    }
}

#[cfg(test)]
mod tests;
