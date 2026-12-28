//! A connection's stamp margin: how far before the newest answered ping went out a quote read after
//! its pong may be stamped. A venue that writes a pong ahead of quotes already queued for the
//! connection sends those quotes after it, so they look sent after the ping, and the limit on a
//! quote's age (`feeds::venue::delay`) no longer holds. Massive's futures feed did so on a busy
//! connection held far behind (`docs/security-model.md`). A connection with a margin drops a quote
//! stamped more than the margin before that ping, so a quote it keeps is never older than the
//! limit plus the margin, and it re-dates no quiet book (`feeds::venue::overtaken`).

use std::time::Duration;

use anyhow::ensure;
use tokio_tungstenite::tungstenite::http::Uri;

use crate::config::{Venue, VenueConnection};

/// The tightest margin a connection may set: the largest stamp lag measured on an honest feed read at
/// once, Massive's forex feed's 1.24 s, whose stamps are whole seconds, with room. A tighter margin
/// would drop quotes that no pong overtook.
const MIN_STAMP_MARGIN: Duration = Duration::from_millis(1_500);

/// The margin of a Massive futures connection that sets none: the feed's own stamp lag, at most 1.0 s
/// as measured, and 1 s of room for the node's clock against the exchange's.
const MASSIVE_FUTURES_STAMP_MARGIN: Duration = Duration::from_secs(2);

impl VenueConnection {
    /// The margin this connection drops quotes by: the one it sets, else for Massive's futures feed,
    /// whose pongs were measured to overtake queued quotes, `MASSIVE_FUTURES_STAMP_MARGIN`; none for
    /// any other feed, whose pongs were measured to stay behind them, or which a production build
    /// refuses (`Venue::pong_order_measured`).
    pub fn stamp_margin(&self) -> Option<Duration> {
        self.stamp_margin.or_else(|| self.is_massive_futures().then_some(MASSIVE_FUTURES_STAMP_MARGIN))
    }

    fn is_massive_futures(&self) -> bool {
        self.venue == Venue::Massive && self.url.parse::<Uri>().is_ok_and(|uri| uri.path() == "/futures")
    }

    /// Error cases:
    /// - a margin set tighter than `MIN_STAMP_MARGIN`
    pub(super) fn validate_stamp_margin(&self) -> anyhow::Result<()> {
        ensure!(
            self.stamp_margin.is_none_or(|margin| margin >= MIN_STAMP_MARGIN),
            "{} stamp_margin must be at least {MIN_STAMP_MARGIN:?}, or it drops quotes no pong overtook",
            self.venue.name()
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::feeds_tests::with_vendors;

    #[test]
    fn a_massive_futures_connection_drops_by_its_default_margin_and_no_other_by_any() {
        let cfg = with_vendors();
        let venues = cfg.feeds.venues.as_ref().unwrap();
        for conn in &venues.connections {
            let futures = conn.venue == Venue::Massive && conn.url.ends_with("/futures");
            assert_eq!(conn.stamp_margin(), futures.then_some(MASSIVE_FUTURES_STAMP_MARGIN), "{}", conn.url);
        }
        assert!(venues.connections.iter().any(|conn| conn.stamp_margin().is_some()));
    }

    #[test]
    fn a_margin_set_is_kept_and_one_tighter_than_an_honest_lag_is_refused() {
        let mut cfg = with_vendors();
        let venues = cfg.feeds.venues.as_mut().unwrap();
        let forex = venues.connections.iter().position(|conn| conn.url.ends_with("/forex")).unwrap();
        venues.connections[forex].stamp_margin = Some(Duration::from_secs(3));
        assert_eq!(venues.connections[forex].stamp_margin(), Some(Duration::from_secs(3)));
        venues.validate().unwrap();
        venues.connections[forex].stamp_margin = Some(MIN_STAMP_MARGIN - Duration::from_millis(1));
        let err = venues.validate().unwrap_err().to_string();
        assert!(err.contains("stamp_margin must be at least"), "{err}");
    }
}
