//! Quotes a venue sent before a ping whose pong it wrote ahead of them. On a connection with a stamp
//! margin (`VenueConnection::stamp_margin`), a book read after a pong but stamped more than the
//! margin before that ping went out shows the venue's pongs overtaking its queue. The book is dropped
//! and the connection ends, so the quotes queued behind it go with it, and the next connection
//! starts with none queued. A quote the connection keeps is therefore at most the delay bound plus
//! the margin old (see `delay`).
//!
//! The connection's pongs still re-date quiet books (see `standing`): the contracts that price the
//! futures markets often go more than a second without a quote, and their markets would otherwise
//! have no price for that time. A
//! pong that overtakes queued quotes by no more than the margin re-dates a book by at most the margin
//! past when its venue last showed it, as a kept quote is aged. One that overtakes them by more
//! re-dates the books it finds quiet once, and the first book after it ends the connection.

use tracing::{info, warn};

use crate::feeds::venue::{Book, VenueFeed};

impl VenueFeed {
    /// Whether `book` is stamped more than the connection's stamp margin before the newest answered
    /// ping went out (see `DelayProbe::behind_answered`), so that the connection ends. The first such
    /// book raises `venue_quote_overtaken`, and the next book kept, on this connection or a later
    /// one, resolves it.
    pub(super) fn overtaken(&mut self, book: &Book) -> bool {
        let Some(margin) = self.stamp_margin else { return false };
        let (venue, feed) = (self.conn.venue.name(), self.conn.url.as_str());
        if self.delay.behind_answered(book.ts, margin) {
            self.standing.forget(&book.symbol);
            if !std::mem::replace(&mut self.overtake_alerted, true) {
                let symbol = book.symbol.as_str();
                warn!(
                    alert = "venue_quote_overtaken",
                    venue,
                    feed,
                    "venue sent {symbol}'s quote stamped more than {margin:?} before a ping it had answered: the \
                     pong overtook queued quotes, so the connection ends with them"
                );
            }
            return true;
        }
        if std::mem::take(&mut self.overtake_alerted) {
            info!(alert_resolved = "venue_quote_overtaken", venue, feed, "venue quotes back behind its pongs");
        }
        false
    }
}

#[cfg(test)]
mod tests;
