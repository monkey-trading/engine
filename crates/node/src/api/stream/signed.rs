//! Signed stream connections (`signed=1`): each message goes out wrapped in a frame the enclave key
//! signs (`engine_wire::SignedFrame`), numbered from 0 on its connection, bound to the client's
//! challenge and the request that opened the connection, and chained to the frame before it. Every
//! frame carries ECDSA; a chain point carries the ML-DSA half too, which covers every frame before it
//! (`engine_wire::frames`): every heartbeat, the close, and a data frame once
//! `PQ_POINT_INTERVAL_MS`, `PQ_POINT_FRAMES` frames or `PQ_POINT_BYTES` have passed since the last point.
//! A message of `PQ_POINT_BYTES` or more goes alone between points, after a bare point over the frames
//! before it, so a slow client's verifier holds none of them through its transfer. No frame waits for a
//! point. A signed heartbeat naming the log head goes out at least every
//! `api.heartbeat_interval`, so a client can tell a quiet log from a held-back one. A frame is signed
//! only at a time trusted time bounds; with none, the connection closes, and the client can resume it,
//! the frames since its last point unconfirmed. A connection the server ends while it can still sign
//! ends with a signed `close` frame, a point, before the server closes it.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::Message;
use engine_wire::{
    BarePoint, Connection, FRAME_VERSION, FRAME_VERSION_V2, PQ_POINT_BYTES, PQ_POINT_FRAMES, PQ_POINT_INTERVAL_MS,
};
use futures_util::Sink;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::time::{Instant, Interval, MissedTickBehavior, interval};
use tracing::{error, info};

use crate::api::stream::send_text;
use crate::api::{FrameSignature, Signing};
use crate::log::{Manifest, Offset};
use crate::log_heads::SignedHead;

/// One signed connection's framing state.
pub(super) struct Framing {
    signing: Arc<Signing>,
    connection: Connection,
    manifest: watch::Receiver<Manifest>,
    /// The next frame's place on the connection.
    n: u64,
    /// The digest of the last frame sent; zero before the first.
    previous: [u8; 32],
    /// When the last chain point went out, and its place; `None` before the first.
    point: Option<(Instant, u64)>,
    /// The escaped bytes of the messages framed since the last chain point.
    unpointed: usize,
    heartbeats: Interval,
    /// The v2 heads the enclave signs, each sent once as it changes.
    heads: Option<watch::Receiver<Option<SignedHead>>>,
    /// Whether the connection carries v2 frames, which name their history (`version=2`).
    v2: bool,
}

/// The message a signed head's frame carries: the head, its epoch and its signature.
#[derive(Serialize)]
#[serde(tag = "type", rename = "log_head")]
struct LogHead<'a> {
    #[serde(flatten)]
    signed: &'a SignedHead,
}

/// A message framed: its frame, and the bare chain point that goes before it when the message is long
/// enough to go alone between points (`PQ_POINT_BYTES`).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Framed {
    pub(super) before: Option<String>,
    pub(super) frame: String,
}

impl Framed {
    /// `frame` with no point before it.
    pub(super) fn alone(frame: String) -> Self {
        Self { before: None, frame }
    }
}

/// Why a frame was not made, which closes the connection.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Unsigned {
    /// Trusted time does not bound the host clock, or the liveness rule's fence stops the enclave.
    Time,
    /// A v2 connection has no history to name (`Signing::history`).
    NoHistory,
    /// The ML-DSA half could not be signed, which `response_signing_failed` has paged.
    Failed,
}

/// The message the server's last frame on a connection it ends carries: why it ends it.
#[derive(Serialize)]
#[serde(tag = "type", rename = "close")]
struct Close<'a> {
    reason: &'a str,
}

/// The message a heartbeat frame carries: the last log entry the node has flushed, or `null` before
/// the first.
#[derive(Serialize)]
#[serde(tag = "type", rename = "heartbeat")]
struct Heartbeat {
    head: Option<Offset>,
}

impl Framing {
    /// Framing for `connection`, with heartbeats naming the head `manifest` publishes, and, with
    /// `heads`, the log heads the enclave signs; its first heartbeat is due at once.
    pub(super) fn new(
        signing: Arc<Signing>,
        connection: Connection,
        manifest: watch::Receiver<Manifest>,
        heads: bool,
    ) -> Self {
        let mut heartbeats = interval(signing.heartbeat_interval);
        // A subscriber that was slow to read gets one heartbeat, not a burst of missed ones.
        heartbeats.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // Only a connection that asked for heads gets them, the newest first, so a follower that
        // connects has it at once.
        let heads = signing.heads.clone().filter(|_| heads).map(|mut heads| {
            heads.mark_changed();
            heads
        });
        let (n, previous, point, unpointed) = (0, [0; 32], None, 0);
        Self { signing, connection, manifest, n, previous, point, unpointed, heartbeats, heads, v2: false }
    }

    /// This framing, for a connection opened with `version=2`: each frame names the history it comes from.
    pub(super) fn v2(self) -> Self {
        Self { v2: true, ..self }
    }

    /// `msg` as the connection's next data frame, signed over its place, the node's time, the
    /// connection, and the frame before it, and a chain point once one is due; after a bare point over
    /// the frames before it when `msg` goes alone (`PQ_POINT_BYTES`).
    /// Error cases:
    /// - trusted time does not bound the host clock, leaving the place unused, or signing fails
    pub(super) fn frame(&mut self, msg: String) -> Result<Framed, Unsigned> {
        let escaped = serde_json::to_string(&msg).expect("a string encodes");
        self.frame_parts(&Sha256::digest(msg.as_bytes()).into(), &escaped)
    }

    /// `frame` for a message already hashed and escaped, as `StreamMsg::framed` holds them once for
    /// every connection: only the place, time, chain and signatures are this connection's.
    /// Error cases:
    /// - see `frame`
    pub(super) fn frame_parts(&mut self, sha256: &[u8; 32], escaped: &str) -> Result<Framed, Unsigned> {
        let alone = escaped.len() >= PQ_POINT_BYTES;
        // The frames before a message that goes alone are confirmed before its transfer starts, and it
        // is a point itself, confirmed as it arrives.
        let unsent = (self.point, self.unpointed);
        let before = if alone { self.bare_point() } else { None };
        let point = alone
            || self.unpointed + escaped.len() >= PQ_POINT_BYTES
            || self.point.is_none_or(|(at, n)| {
                at.elapsed() >= Duration::from_millis(PQ_POINT_INTERVAL_MS) || self.n - n >= PQ_POINT_FRAMES
            });
        match self.signed(sha256, escaped, point) {
            Ok(frame) => Ok(Framed { before, frame }),
            Err(unsigned) => {
                // The bare point goes unsent, so a halt's own point (`bare_point`) is made again.
                (self.point, self.unpointed) = unsent;
                Err(unsigned)
            }
        }
    }

    /// `msg` as the connection's next frame, a chain point: a heartbeat, or the close.
    /// Error cases:
    /// - see `frame`
    fn point(&mut self, msg: &str) -> Result<String, Unsigned> {
        let escaped = serde_json::to_string(msg).expect("a string encodes");
        self.signed(&Sha256::digest(msg.as_bytes()).into(), &escaped, true)
    }

    /// The signed `close` frame, a chain point, that the server sends before it ends the connection
    /// for `reason`.
    /// Error cases:
    /// - see `frame`
    pub(super) fn close(&mut self, reason: &str) -> Result<String, Unsigned> {
        self.point(&serde_json::to_string(&Close { reason }).expect("a close encodes"))
    }

    /// A bare chain point over the last frame sent (`engine_wire::BarePoint`), as trusted time halts the
    /// frames or before a message that goes alone: its ML-DSA signature needs no new time. `None` when
    /// that frame is a point already, none was sent, the liveness rule's fence stops the enclave, or
    /// signing fails, which pages `response_signing_failed`.
    pub(super) fn bare_point(&mut self) -> Option<String> {
        let last = self.n.checked_sub(1)?;
        if self.point.is_some_and(|(_, point)| point == last) {
            return None;
        }
        let pq = match self.signing.sign_point(self.previous)? {
            Ok(pq) => pq,
            Err(e) => {
                error!(alert = "response_signing_failed", "signing a stream's chain point: {e:#}");
                return None;
            }
        };
        (self.point, self.unpointed) = (Some((Instant::now(), last)), 0);
        Some(serde_json::to_string(&BarePoint { n: last, pq }).expect("a point encodes"))
    }

    /// The message hashed as `sha256` and escaped as `escaped`, framed in the next place, with an
    /// ML-DSA signature when it is a chain point (`point`).
    /// Error cases:
    /// - see `frame`
    fn signed(&mut self, sha256: &[u8; 32], escaped: &str, point: bool) -> Result<String, Unsigned> {
        let time = self.signing.time_ms().ok_or(Unsigned::Time)?;
        let head = if self.v2 { Some(self.signing.history().ok_or(Unsigned::NoHistory)?) } else { None };
        let place = (self.n, time);
        let message = (sha256, head.as_ref());
        let signed = self.signing.sign_frame_of_hash(&self.connection, &self.previous, place, message, point);
        let FrameSignature { digest, sig, pq } = signed.map_err(|e| {
            error!(alert = "response_signing_failed", "signing a stream frame: {e:#}");
            Unsigned::Failed
        })?;
        // The bytes `serde_json` writes for a `SignedFrame`, which the frame tests hold it to.
        let sig = serde_json::to_string(&sig).expect("a string encodes");
        let mut frame = String::with_capacity(escaped.len() + sig.len() + pq.as_ref().map_or(0, String::len) + 72);
        let version = if self.v2 { FRAME_VERSION_V2 } else { FRAME_VERSION };
        let _ = write!(frame, r#"{{"v":{version},"n":{},"time":{time},"#, self.n);
        if let Some(head) = head {
            let _ = write!(frame, r#""head":{},"#, serde_json::to_string(&head).expect("a head encodes"));
        }
        frame.push_str(r#""msg":"#);
        frame.push_str(escaped);
        let _ = write!(frame, r#","sig":{sig}"#);
        match pq {
            Some(pq) => {
                let _ = write!(frame, r#","pq":"{pq}""#);
                (self.point, self.unpointed) = (Some((Instant::now(), self.n)), 0);
            }
            None => self.unpointed += escaped.len(),
        }
        frame.push('}');
        (self.previous, self.n) = (digest, self.n + 1);
        Ok(frame)
    }

    /// The next heartbeat frame, a chain point, once it is due, or the next signed head the enclave
    /// signs, framed, or bare while trusted time does not bound the host clock. Cancel-safe: the frame
    /// is made in the poll that finds the heartbeat due.
    /// Error cases:
    /// - a heartbeat cannot be signed (see `frame`), but for a trusted-time halt on a connection with
    ///   heads, which skips it
    pub(super) async fn next_heartbeat(&mut self) -> Result<Framed, Unsigned> {
        loop {
            tokio::select! {
                _ = self.heartbeats.tick() => {
                    let head = self.manifest.borrow().flushed;
                    let heartbeat = self.point(&serde_json::to_string(&Heartbeat { head }).expect("a heartbeat encodes"));
                    // An operator carrying its heads keeps the connection through a trusted-time halt
                    // for them: they verify on their own, so only the heartbeat is skipped, once a bare
                    // point has confirmed the frames before the halt.
                    if heartbeat == Err(Unsigned::Time) && self.heads.is_some() {
                        match self.bare_point() {
                            Some(point) => return Ok(Framed::alone(point)),
                            None => continue,
                        }
                    }
                    return heartbeat.map(Framed::alone);
                }
                changed = changed(&mut self.heads) => {
                    let signed = match changed {
                        Some(signed) => signed,
                        None => {
                            // The poster stopped: no more heads come.
                            self.heads = None;
                            continue;
                        }
                    };
                    let Some(signed) = signed else { continue };
                    let msg = serde_json::to_string(&LogHead { signed: &signed }).expect("a signed head encodes");
                    // Through a trusted-time halt a held head goes out bare, outside any frame: its own
                    // signature, over the block it binds, verifies it without the frame's time.
                    return Ok(self.frame(msg.clone()).unwrap_or_else(|_| Framed::alone(msg)));
                }
            }
        }
    }
}

/// Sends a signed connection's `close` frame for `reason`, a chain point that confirms every frame
/// before it, while trusted time still bounds the host clock; an unsigned connection, or one that
/// cannot sign it, ends with the frames since its last point unconfirmed.
pub(super) async fn close_signed<S: Sink<Message> + Unpin>(
    sink: &mut S,
    framing: Option<&mut Framing>,
    reason: &str,
    send_timeout: Duration,
) {
    let Some(framing) = framing else { return };
    match framing.close(reason) {
        Ok(close) => _ = send_text(sink, close, send_timeout, None).await,
        Err(unsigned) => halted(sink, framing, (unsigned, None), send_timeout).await,
    }
}

/// Ends a signed connection whose next frame, the message at `offset` or a heartbeat, could not be
/// signed: when trusted time gave no time to sign at, or a v2 connection no history to name, after a bare chain
/// point over the last frame sent, so none stays unconfirmed; a signing failure has paged already.
pub(super) async fn halted<S: Sink<Message> + Unpin>(
    sink: &mut S,
    framing: &mut Framing,
    (unsigned, offset): (Unsigned, Option<Offset>),
    send_timeout: Duration,
) {
    let why = match unsigned {
        Unsigned::Time => "trusted time does not bound the host clock",
        Unsigned::NoHistory => "a v2 connection has no history to name",
        Unsigned::Failed => return,
    };
    info!(offset = offset.map(display), "closing a signed subscriber: {why}");
    if let Some(point) = framing.bare_point() {
        let _ = send_text(sink, point, send_timeout, None).await;
    }
}

/// The connection's next heartbeat frame once it is due, or why it could not be signed
/// (`Framing::next_heartbeat`); never, on an unsigned connection.
pub(super) async fn next_heartbeat(framing: &mut Option<Framing>) -> Result<Framed, Unsigned> {
    match framing {
        Some(framing) => framing.next_heartbeat().await,
        None => std::future::pending().await,
    }
}

/// The next signed head `heads` carries once it changes; never without one, and `None` once its
/// sender is gone.
async fn changed(heads: &mut Option<watch::Receiver<Option<SignedHead>>>) -> Option<Option<SignedHead>> {
    match heads {
        Some(heads) => {
            heads.changed().await.ok()?;
            Some(heads.borrow_and_update().clone())
        }
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod bench;
#[cfg(test)]
mod points_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod v2_tests;
