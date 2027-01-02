//! `/v1/stream`: the public log over a WebSocket. A subscriber that names an offset gets the log
//! from there, read from disk, then live messages, each once and in offset order. A subscriber
//! that falls behind the live channel reads from disk again from its last offset instead of being
//! dropped. A subscriber that stops reading is closed, and can resume. Subscribers are capped by
//! `api.max_subscribers`, and what a subscriber sends is read and dropped, so its close is
//! answered. A subscriber that asks for `signed=1` gets each message in a signed frame, with
//! heartbeats (`signed`), and may ask for an account's executable quotes (`quotes`); without
//! `signed=1`, the messages go out as they are and what the subscriber sends is dropped. A signed subscriber may wrap
//! its quotes op to the enclave's encryption key, when every frame after it goes out wrapped too (`wrapped`).

use std::collections::VecDeque;
use std::future::pending;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};
use axum::Error;
use axum::extract::ws::{CloseFrame, Message, WebSocketUpgrade, close_code};
use axum::extract::{Query, State};
use axum::http::Uri;
use axum::response::Response;
use engine_wire::Connection;
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use prometheus_client::metrics::histogram::Histogram;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast, watch};
use tokio::task::coop::consume_budget;
use tokio::time::timeout;
use tracing::field::display;
use tracing::{Instrument, Span, error, info};

use crate::api::{ApiError, ApiState};
use crate::log::{LogReader, Manifest, Offset};
use crate::sequencer::StreamMsg;
mod backfill;
use backfill::{read_batch, read_holding};
mod notice;
mod params;
mod quotes;
mod signed;
mod start;
mod status;
mod wrapped;
use notice::NoticeFeed;
use params::StreamParams;
use quotes::Quotes;
use signed::{Framed, Framing, close_signed, halted, next_heartbeat};
use status::StatusFeed;
use wrapped::{Opening, WrappingSink};

/// Subscribers reading a batch from disk at once, each holding one checked chunk of a segment while
/// it reads. A subscriber keeps up to `BACKFILL_BATCH` decoded messages after it reads them.
pub const MAX_BACKFILLS: usize = 16;

/// What a signed connection subscribes to besides the log: its quotes with the inbox they read and what opens the
/// client's messages for it, its status frames and its notice frames.
type Subscriptions = (Option<(Quotes, watch::Sender<String>, Opening)>, Option<StatusFeed>, Option<NoticeFeed>);

/// How a subscriber's input ended.
enum Ended {
    /// It sent a close.
    Closed,
    /// It failed or disconnected.
    Dropped,
    /// It sent what the connection does not accept, for the reason given.
    Refused(&'static str),
}

/// One subscriber's messages, in offset order, each once.
pub(crate) struct Feed {
    live: broadcast::Receiver<Arc<StreamMsg>>,
    log_dir: PathBuf,
    manifest: watch::Receiver<Manifest>,
    /// Shared by every subscriber; one is held while reading a batch from disk.
    backfills: Arc<Semaphore>,
    /// The lowest offset not yet yielded; `None` until a live-only feed yields its first message.
    next: Option<Offset>,
    /// Reading authenticated completed descriptors or the writer-committed active prefix.
    /// The compatible Manifest watch carries a lazy catalog, never a hydrated historical Vec.
    /// Reading from disk until it reaches what has been written.
    catching_up: bool,
    reader: Option<LogReader>,
    /// Read from disk, not yet yielded.
    backlog: VecDeque<Arc<StreamMsg>>,
    /// Where each live message's time from its stamp to its send goes, when timed (`timed`).
    sent: Option<Histogram>,
    /// Whether its reads of the disk hold the segments they read from the local window (`unheld`).
    holding: bool,
}

impl Feed {
    /// A feed that starts at `start`, or with the next live message if `None`. Each read of the disk
    /// first subscribes to `live` again, so every message is either on disk by then or still to come
    /// live: the sequencer publishes a batch as flushed before it sends the batch's messages.
    pub(crate) fn new(
        live: broadcast::Receiver<Arc<StreamMsg>>,
        log_dir: PathBuf,
        manifest: watch::Receiver<Manifest>,
        backfills: Arc<Semaphore>,
        start: Option<Offset>,
    ) -> Self {
        let (catching_up, reader, backlog) = (start.is_some(), None, VecDeque::new());
        let (sent, holding) = (None, true);
        Self { live, log_dir, manifest, backfills, next: start, catching_up, reader, backlog, sent, holding }
    }

    /// This feed, its reads of the disk holding no segment: a stream client paces its backfill, so the local window
    /// lets a segment go under it, and the backfill then fails with `NotLocal`, naming the archive.
    pub(crate) fn unheld(self) -> Self {
        Self { holding: false, ..self }
    }

    /// This feed, timing each live message it is sent from its stamp into `sent`.
    pub(crate) fn timed(self, sent: Histogram) -> Self {
        Self { sent: Some(sent), ..self }
    }

    /// The next message, or `None` once the sequencer has stopped.
    /// Error cases:
    /// - the log on disk cannot be read (see `LogReader`)
    /// - the next live message does not follow the last one yielded, so history is missing from
    ///   the log on disk
    pub(crate) async fn next(&mut self) -> anyhow::Result<Option<Arc<StreamMsg>>> {
        loop {
            if let Some(msg) = self.backlog.pop_front() {
                self.next = Some(msg.offset.next());
                return Ok(Some(msg));
            }
            if self.catching_up {
                // Catching up starts only from a start offset, or after a lag once one is set.
                let from = self.next.expect("a feed catches up from a known offset");
                let permit: OwnedSemaphorePermit =
                    self.backfills.clone().acquire_owned().await.expect("the backfill semaphore is never closed");
                // The channel keeps each message until every subscriber has taken it, so a feed reading
                // the disk would hold all it was sent meanwhile, up to the channel's capacity. What was
                // sent before this read is on disk for it.
                self.live = self.live.resubscribe();
                let (dir, manifest, reader) = (self.log_dir.clone(), self.manifest.clone(), self.reader.take());
                let holding = self.holding;
                let (reader, batch) = read_holding(permit, move || read_batch(&dir, manifest, (from, holding), reader))
                    .await
                    .context("log reader task")??;
                self.catching_up = reader.is_some();
                self.reader = reader;
                self.backlog.extend(batch);
                continue;
            }
            match self.live.recv().await {
                // Before the next offset to yield: already yielded, or before the start.
                Ok(msg) if self.next.is_some_and(|next| msg.offset < next) => {}
                Ok(msg) => {
                    if let Some(next) = self.next {
                        ensure!(
                            // The next seq follows only once this one has yielded its command.
                            msg.offset == next || (next.index > 0 && msg.offset == Offset::start_of(next.seq + 1)),
                            "messages from {next} up to {} are missing from the log on disk",
                            msg.offset
                        );
                    }
                    self.next = Some(msg.offset.next());
                    return Ok(Some(msg));
                }
                // What the channel dropped is on disk. A live-only feed that has yielded nothing yet
                // has no gap: it starts at whatever the channel still holds.
                Err(RecvError::Lagged(_)) => self.catching_up = self.next.is_some(),
                Err(RecvError::Closed) => return Ok(None),
            }
        }
    }
}

/// Upgrades to a WebSocket that streams the public log: live from now by default, or from `after`
/// or `from` through what is on disk and then live, in signed frames with `signed=1`. The
/// subscriber holds one of the capped places until it disconnects, and may send messages up to
/// `api.max_body_bytes`.
/// Error cases:
/// - both `after` and `from` are given
/// - `signed` is not `1`, it comes without a `challenge` or a `challenge` without it, or the
///   challenge is not 64 hex characters
/// - `heads`, `status` or `notice` is not `1`, or comes without `signed=1`
/// - `version` is not `1` or `2`, or is `2` without `signed=1`
/// - `after` or `from` is before the first segment this host holds, which only the log's archive does
/// - every subscriber place is taken
pub async fn stream(
    State(s): State<ApiState>,
    Query(params): Query<StreamParams>,
    uri: Uri,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let start = start::offset(params.after, params.from)?;
    let params::Wants { heads, status, notice, v2 } = params.wants()?;
    let status = status.then(|| StatusFeed::new(&s, s.limits.quote_interval));
    let notice = notice.then(|| NoticeFeed::new(&s, s.limits.quote_interval));
    let signed = match (params.signed, params.challenge.as_deref()) {
        (None, None) => None,
        (Some(1), Some(challenge)) => {
            let challenge = engine_wire::parse_challenge(challenge)
                .ok_or_else(|| ApiError::BadRequest("challenge must be 64 hex characters".into()))?;
            // Frames bind the request exactly as the client sent it, start included.
            let request = uri.path_and_query().map_or(uri.path(), |request| request.as_str());
            let connection = Connection::new(challenge, request);
            let framing = Framing::new(s.signing.clone(), connection, s.manifest.clone(), heads);
            let framing = if v2 { framing.v2() } else { framing };
            let (inbox, requests) = watch::channel(String::new());
            let (handoff, sealer) = tokio::sync::oneshot::channel();
            let opening = Opening::new(s.signing.clone(), (s.limits.require_wrapped, s.limits.max_body_bytes), handoff);
            let quotes = Quotes::new(
                s.tx.downgrade(),
                s.manifest.clone(),
                requests,
                s.limits.quote_interval,
                s.limits.quote_max_markets,
                s.limits.quote_reads(),
            );
            Some((framing, quotes, inbox, opening, sealer))
        }
        (Some(1), None) => return Err(ApiError::BadRequest("signed=1 needs a challenge".into())),
        (None, Some(_)) => return Err(ApiError::BadRequest("a challenge needs signed=1".into())),
        (Some(_), _) => return Err(ApiError::BadRequest("signed must be 1".into())),
    };
    Span::current().record("id", display(start.map_or_else(|| "live".to_owned(), |from| from.to_string())));
    start::ensure_held(&s.log_dir, &s.manifest, start).await?;
    let place = s.limits.subscribe()?;
    let feed = Feed::new(s.stream.subscribe(), s.log_dir.clone(), s.manifest.clone(), s.backfills.clone(), start)
        .timed(s.limits.stream_seconds())
        .unheld();
    let (send_timeout, span) = (s.limits.send_timeout, Span::current());
    // A wrapped op needs more room than the op it carries, which `Opening` holds to `api.max_body_bytes`. Only a signed
    // connection reads a client's ops.
    let max_message = match signed {
        Some(_) => crate::api::wrapped::body_limit(s.limits.max_body_bytes),
        None => s.limits.max_body_bytes,
    };
    let ws = ws.max_message_size(max_message).max_frame_size(max_message);
    Ok(ws.on_upgrade(move |socket| {
        async move {
            let (framing, quotes, sealer) = match signed {
                Some((framing, quotes, inbox, opening, sealer)) => {
                    (Some(framing), Some((quotes, inbox, opening)), Some(sealer))
                }
                None => (None, None, None),
            };
            forward(socket, feed, send_timeout, (framing, sealer), (quotes, status, notice)).await;
            drop(place);
        }
        .instrument(span)
    }))
}

/// Sends the feed to one subscriber until it closes or disconnects, stops reading for
/// `send_timeout`, or the sequencer stops. What the subscriber sends is read alongside, so its
/// close is answered while messages are still waiting for it. With `quotes`, what a subscriber
/// sends goes to its quote subscription, whose messages join the feed's; once it sends a wrapped message, the
/// frames go out wrapped through the sealer `sealer` receives (`wrapped`). A subscriber that sends what the
/// connection does not accept is closed with the reason.
async fn forward<S>(
    socket: S,
    feed: Feed,
    send_timeout: Duration,
    (framing, sealer): (Option<Framing>, Option<tokio::sync::oneshot::Receiver<engine_wire::wrap::EnclaveSealer>>),
    (quotes, status, notice): Subscriptions,
) where
    S: Sink<Message> + Stream<Item = Result<Message, Error>> + Unpin,
{
    let (sink, mut input) = socket.split();
    let mut sink = match sealer {
        Some(sealer) => WrappingSink::new(sink, sealer),
        None => WrappingSink::clear(sink),
    };
    let (quotes, mut reading) = match quotes {
        Some((quotes, inbox, opening)) => (Some(quotes), Some((inbox, opening))),
        None => (None, None),
    };
    tokio::select! {
        ended = read_until_closed(&mut input, reading.as_mut()) => match ended {
            // Sends the close reply queued when the close was read.
            Ended::Closed => { let _ = timeout(send_timeout, sink.close()).await; }
            Ended::Refused(reason) => {
                let close = Message::Close(Some(CloseFrame { code: close_code::POLICY, reason: reason.into() }));
                let _ = timeout(send_timeout, sink.send(close)).await;
            }
            Ended::Dropped => {}
        },
        () = send_feed(&mut sink, feed, send_timeout, framing, (quotes, status, notice)) => {}
    }
}

/// Reads what the subscriber sends, which also answers its pings, until it closes, fails or disconnects, or sends
/// what the connection does not accept. With `reading`, text and binary messages go through its opening, and the op
/// each carries to its inbox; without, they are dropped.
async fn read_until_closed<S: Stream<Item = Result<Message, Error>> + Unpin>(
    input: &mut S,
    mut reading: Option<&mut (watch::Sender<String>, Opening)>,
) -> Ended {
    while let Some(Ok(msg)) = input.next().await {
        match (msg, reading.as_deref_mut()) {
            (Message::Close(_), _) => return Ended::Closed,
            (msg @ (Message::Text(_) | Message::Binary(_)), Some((inbox, opening))) => match opening.receive(msg) {
                Ok(Some(op)) => {
                    inbox.send_replace(op);
                }
                Ok(None) => {}
                Err(reason) => return Ended::Refused(reason),
            },
            _ => {}
        }
        // A subscriber that floods its input yields to its own stream, so it is still sent to.
        consume_budget().await;
    }
    Ended::Dropped
}

/// Sends the feed until the subscriber disconnects, stops reading for `send_timeout`, or the
/// sequencer stops; with `framing`, in signed frames between heartbeats and the messages of its
/// `quotes`, and, when the server ends the connection itself, a signed `close` frame last.
async fn send_feed<S: Sink<Message> + Unpin>(
    sink: &mut S,
    mut feed: Feed,
    send_timeout: Duration,
    mut framing: Option<Framing>,
    (mut quotes, mut status, mut notice): (Option<Quotes>, Option<StatusFeed>, Option<NoticeFeed>),
) {
    let timed = feed.sent.clone();
    loop {
        let next = feed.next();
        tokio::pin!(next);
        // The feed's read stays in flight while heartbeats go out, so a slow backfill still ends.
        let msg = loop {
            let texts = tokio::select! {
                msg = &mut next => break msg,
                heartbeat = next_heartbeat(&mut framing) => {
                    let heartbeat = match heartbeat {
                        Ok(heartbeat) => heartbeat,
                        Err(unsigned) => {
                            // Only a signed connection has heartbeats.
                            if let Some(framing) = framing.as_mut() {
                                halted(sink, framing, (unsigned, None), send_timeout).await;
                            }
                            return;
                        }
                    };
                    if !send_framed(sink, heartbeat, send_timeout, None).await {
                        return;
                    }
                    continue;
                }
                texts = next_quotes(&mut quotes) => texts,
                texts = next_status(&mut status) => texts,
                texts = next_notice(&mut notice) => texts,
            };
            // Quotes exist only on a signed connection.
            for text in texts {
                let framed = match framing.as_mut() {
                    Some(framing) => match framing.frame(text) {
                        Ok(framed) => framed,
                        Err(unsigned) => return halted(sink, framing, (unsigned, None), send_timeout).await,
                    },
                    None => Framed::alone(text),
                };
                if !send_framed(sink, framed, send_timeout, None).await {
                    return;
                }
            }
        };
        let msg = match msg {
            Ok(Some(msg)) => msg,
            Ok(None) => return close_signed(sink, framing.as_mut(), "the server stopped", send_timeout).await,
            // The local window let a segment go under this backfill, which holds none: the subscriber reads on from
            // the archive.
            Err(e) if e.is::<crate::log::NotLocal>() => {
                return left_the_host(sink, framing.as_mut(), &e, send_timeout).await;
            }
            Err(e) => {
                error!(alert = "stream_backfill_failed", "{e:#}");
                return close_signed(sink, framing.as_mut(), "the server could not read the log", send_timeout).await;
            }
        };
        // Closing rather than skipping keeps the subscriber's view gap-free; it can resume.
        // The encoding, hash and escaping are made once by the first subscriber to send the message.
        let framed = match framing.as_mut() {
            Some(framing) => match msg.framed() {
                Ok(framed) => match framing.frame_parts(&framed.sha256, &framed.escaped) {
                    Ok(framed) => framed,
                    Err(unsigned) => return halted(sink, framing, (unsigned, Some(msg.offset)), send_timeout).await,
                },
                Err(e) => {
                    encode_failed(&msg, e);
                    return close_signed(sink, Some(framing), "the server could not encode a message", send_timeout)
                        .await;
                }
            },
            None => match msg.json() {
                Ok(json) => Framed::alone(json.to_owned()),
                Err(e) => return encode_failed(&msg, e),
            },
        };
        if !send_framed(sink, framed, send_timeout, Some(msg.offset)).await {
            return;
        }
        note_sent(timed.as_ref(), &msg);
    }
}

/// Times `msg`, just sent, from its stamp into `sent`: a live message only, since one read back from
/// the log carries no stamp on the monotonic clock.
fn note_sent(sent: Option<&Histogram>, msg: &StreamMsg) {
    if let (Some(sent), Some(stamped)) = (sent, msg.stamped()) {
        sent.observe(stamped.elapsed().as_secs_f64());
    }
}

/// Logs a message that did not encode; the subscriber closes rather than skip it, and can resume.
fn encode_failed(msg: &StreamMsg, e: &str) {
    error!(alert = "stream_encode_failed", "encoding the message at {}: {e}", msg.offset);
}

/// The connection's next quote messages; never, with no quote subscription.
async fn next_quotes(quotes: &mut Option<Quotes>) -> Vec<String> {
    match quotes {
        Some(quotes) => quotes.next().await,
        None => pending().await,
    }
}

/// The connection's next notice message; never, without `notice=1`.
async fn next_notice(notice: &mut Option<NoticeFeed>) -> Vec<String> {
    match notice {
        Some(notice) => notice.next().await,
        None => std::future::pending().await,
    }
}

/// The connection's next status message; never, without `status=1`.
async fn next_status(status: &mut Option<StatusFeed>) -> Vec<String> {
    match status {
        Some(status) => status.next().await,
        None => pending().await,
    }
}

/// Closes a subscriber whose backfill reached a segment this host no longer holds, `e`, naming the archive,
/// a signed one after its `close` frame.
async fn left_the_host<S: Sink<Message> + Unpin>(
    sink: &mut S,
    framing: Option<&mut Framing>,
    e: &anyhow::Error,
    send_timeout: Duration,
) {
    info!("closing a subscriber whose backfill reached a segment this host no longer holds: {e:#}");
    let reason = "the log's next segment left this host: read on from the public archive";
    close_signed(sink, framing, reason, send_timeout).await;
    let close = Message::Close(Some(CloseFrame { code: close_code::NORMAL, reason: reason.into() }));
    let _ = timeout(send_timeout, sink.send(close)).await;
}

/// Sends `framed`, the message at `offset` or a heartbeat, after the bare point before it; `false` once
/// the subscriber has disconnected or stopped reading for `send_timeout`.
async fn send_framed<S: Sink<Message> + Unpin>(
    sink: &mut S,
    Framed { before, frame }: Framed,
    send_timeout: Duration,
    offset: Option<Offset>,
) -> bool {
    if let Some(point) = before
        && !send_text(sink, point, send_timeout, offset).await
    {
        return false;
    }
    send_text(sink, frame, send_timeout, offset).await
}

/// Sends `text`, the message at `offset` or a heartbeat; `false` once the subscriber has
/// disconnected or stopped reading for `send_timeout`.
async fn send_text<S: Sink<Message> + Unpin>(
    sink: &mut S,
    text: String,
    send_timeout: Duration,
    offset: Option<Offset>,
) -> bool {
    match timeout(send_timeout, sink.send(Message::Text(text.into()))).await {
        Ok(Ok(())) => true,
        Ok(Err(_)) => false,
        Err(_) => {
            info!(offset = offset.map(display), "closing a subscriber that stopped reading");
            false
        }
    }
}

#[cfg(test)]
mod archived_tests;
#[cfg(test)]
mod feed_tests;
#[cfg(test)]
mod notice_tests;
#[cfg(test)]
mod status_tests;
#[cfg(test)]
mod tests;
