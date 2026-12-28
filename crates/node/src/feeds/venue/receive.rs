//! Reading one venue message into the books a connection holds for sequencing.

use std::collections::BTreeMap;

use anyhow::{Context, bail};
use tokio::time::timeout;

use crate::feeds::venue::adapter::Adapter;
use crate::feeds::venue::transport::Link;
use crate::feeds::venue::{Frame, Pending, Refusal, VenueFeed, to_quote};

impl VenueFeed {
    /// Reads one text message into `buffered`, refusing what does not parse or check, and sends
    /// any reply the venue's protocol asks for.
    /// Error cases:
    /// - the venue asked for a reconnect, or the adapter's state no longer matches the venue's,
    ///   including a refused book from an adapter that keeps state
    /// - a book stamped more than the connection's stamp margin before the newest answered ping went
    ///   out, so the venue's pong overtook it (see `overtaken`)
    /// - a reply cannot be sent
    pub(super) async fn receive(
        &mut self,
        adapter: &mut Adapter,
        link: &mut Link,
        text: &str,
        buffered: &mut BTreeMap<String, Pending>,
    ) -> anyhow::Result<()> {
        let (now, received) = (self.now_ms(), std::time::Instant::now());
        let books = match adapter.read(text, now) {
            Ok(Frame::Books(books)) => books,
            Ok(Frame::PartlyRefused { books, refused }) => {
                refused.iter().for_each(|reason| self.refuse(reason, text));
                books
            }
            Ok(Frame::Subscribed) => {
                self.subscribed = true;
                return Ok(());
            }
            Ok(Frame::Control) => return Ok(()),
            Ok(Frame::Reply(messages)) => {
                return timeout(self.timing.timeout, link.send_all(messages)).await.context("reply timed out")?;
            }
            Ok(Frame::Reconnect) => bail!("the venue asked for a reconnect"),
            Err(Refusal::Message(reason)) => {
                self.refuse(&reason, text);
                return Ok(());
            }
            Err(Refusal::Connection(reason)) => {
                self.refuse(&reason, text);
                bail!("resyncing: {reason}");
            }
        };
        self.subscribed |= !books.is_empty();
        // A book's age by its venue time shows a venue streaming it from behind, current stream or not.
        books.iter().for_each(|book| self.note_age(&book.symbol, book.ts, now));
        // The adapter has kept what the message changes; only the quotes wait for the stream.
        if !self.stream_current() {
            books.iter().for_each(|book| self.standing.forget(&book.symbol));
            return Ok(());
        }
        for book in books {
            if self.overtaken(&book) {
                bail!("its pong overtook quotes queued before its ping: reconnecting with none queued");
            }
            match to_quote(self.conn.venue, self.consolidated, &self.instruments, book, now) {
                Ok((symbol, quote)) => match self.take_book(&symbol, quote, now, buffered) {
                    Ok(ts) => {
                        self.delay.note_read(&symbol, ts, self.timing.max_delay);
                        buffered.entry(symbol).or_default().note_received(received);
                    }
                    Err(lead_ms) => self.clock_ahead(self.instruments[&symbol].market, lead_ms),
                },
                Err(reason) if adapter.keeps_state() => {
                    self.refuse(&reason, text);
                    bail!("resyncing: {reason}");
                }
                Err(reason) => self.refuse(&reason, text),
            }
        }
        Ok(())
    }
}
