//! A signed stream connection's wrapped quote subscription (`engine_wire::wrap`, `Exchange::Stream`). The client may
//! send its quotes op as a binary message wrapped to the enclave's attested encryption key. That message carries a
//! fresh answer key.
//!
//! From then on, every message that the client sends must be binary and wrapped in that exchange's context. Every
//! frame that the server sends goes out as a binary message wrapped to the answer key. This covers the account's
//! quotes, and also the log's messages, heartbeats, bare chain points and the signed close. Each frame's signature
//! covers its plaintext as on any signed connection. A client therefore unwraps a binary message, and verifies the
//! frame it holds as before.
//!
//! Every frame after the switch is wrapped, not only the quotes. Each frame's digest covers the frame before it. A
//! frame sent in the clear after a wrapped one would therefore let a party that reads the traffic test a guess at the
//! wrapped frame against the clear frame's signature. The frames before the switch carry the public log alone.
//!
//! The server closes the connection, and gives the reason in the WebSocket close frame, in these cases:
//!
//! - a binary message does not open, or opens to something other than UTF-8 text;
//! - a text message follows a wrapped one;
//! - a message's op is longer than `api.max_body_bytes`;
//! - while `api.require_wrapped` is set, the first op comes unwrapped.
//!
//! This module leaves the quote subscription itself to `quotes`, and the framing and signing of frames to `signed`.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::extract::ws::Message;
use engine_wire::wrap::{EnclaveOpener, EnclaveSealer, Exchange, unwrap};
use futures_util::Sink;
use hpke::rand_core::UnwrapErr;
use tokio::sync::oneshot;
use tracing::debug;

use crate::api::Signing;

/// Why the server closes a connection whose client sent something it does not accept.
pub(super) const UNWRAPPED_REFUSED: &str =
    "this server takes quote requests wrapped to its attested encryption key, as binary messages";
const DOES_NOT_OPEN: &str = "a wrapped message does not open under this enclave's encryption key";
const TEXT_AFTER_WRAPPED: &str = "a connection that sent a wrapped message takes only wrapped messages";
const NOT_TEXT: &str = "a wrapped message does not hold text";
const TOO_LONG: &str = "a message's op is longer than api.max_body_bytes";

/// What opens a connection's client messages. It holds the enclave's key and, once the first wrapped message has
/// opened, the exchange's opener. Until then it holds where the exchange's sealer goes.
pub(super) struct Opening {
    signing: Arc<Signing>,
    require_wrapped: bool,
    /// The longest op a message may carry, `api.max_body_bytes`, whether it comes wrapped or not.
    max_op_bytes: usize,
    opener: Option<EnclaveOpener>,
    handoff: Option<oneshot::Sender<EnclaveSealer>>,
}

/// The sink that a signed connection's frames go out through. Until the client's first wrapped message opens, it
/// sends each frame as it is. From then on, it sends each text message wrapped to the exchange's answer key, as a
/// binary message.
pub(super) struct WrappingSink<S> {
    inner: S,
    sealer: Option<EnclaveSealer>,
    pending: Option<oneshot::Receiver<EnclaveSealer>>,
}

impl<S: Sink<Message> + Unpin> Sink<Message> for WrappingSink<S> {
    type Error = S::Error;

    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Pin::new(&mut self.inner).poll_ready(cx)
    }

    /// Sends `item`, wrapped when it is text and the exchange's sealer has arrived. The sealer arrives before the op
    /// that its message carries reaches the quote subscription, so every quote frame goes out wrapped.
    fn start_send(mut self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
        let this = &mut *self;
        if let Some(pending) = &mut this.pending
            && let Ok(sealer) = pending.try_recv()
        {
            (this.sealer, this.pending) = (Some(sealer), None);
        }
        let item = match (&mut this.sealer, item) {
            // A frame is far shorter than the 4 GiB framing counts. A connection also sends far fewer than the 2^64
            // messages that a context seals, because the `hpke` crate counts them in a `u64`. Wrapping cannot fail.
            (Some(sealer), Message::Text(text)) => {
                Message::Binary(sealer.wrap(text.as_bytes()).expect("a frame always wraps").into())
            }
            (_, item) => item,
        };
        Pin::new(&mut this.inner).start_send(item)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Pin::new(&mut self.inner).poll_close(cx)
    }
}

impl<S> WrappingSink<S> {
    /// Returns a sink that sends through `inner`, wrapping once a sealer arrives on `pending`.
    pub(super) fn new(inner: S, pending: oneshot::Receiver<EnclaveSealer>) -> Self {
        Self { inner, sealer: None, pending: Some(pending) }
    }

    /// Returns a sink that never wraps, for a connection that reads no client messages.
    pub(super) fn clear(inner: S) -> Self {
        Self { inner, sealer: None, pending: None }
    }
}

impl Opening {
    /// Returns what opens the client messages of a connection served with `signing`'s key. It hands the exchange's
    /// sealer to `handoff`, accepts ops of up to `max_op_bytes`, and rejects an unwrapped op when `require_wrapped`.
    pub(super) fn new(
        signing: Arc<Signing>,
        (require_wrapped, max_op_bytes): (bool, usize),
        handoff: oneshot::Sender<EnclaveSealer>,
    ) -> Self {
        Self { signing, require_wrapped, max_op_bytes, opener: None, handoff: Some(handoff) }
    }

    /// Returns the op text `message` carries for the quote subscription, `None` for a message that carries none, as a
    /// ping. The first binary message opens the exchange, whose sealer goes to the sink before this returns.
    /// Error cases, each the reason the connection closes with:
    /// - a text message comes while `api.require_wrapped` is set, or after a wrapped one
    /// - a binary message does not open, or holds no UTF-8 text
    /// - the op is longer than `max_op_bytes`
    pub(super) fn receive(&mut self, message: Message) -> Result<Option<String>, &'static str> {
        let bytes = match (message, &mut self.opener) {
            (Message::Text(_), Some(_)) => return Err(TEXT_AFTER_WRAPPED),
            (Message::Text(_), None) if self.require_wrapped => return Err(UNWRAPPED_REFUSED),
            (Message::Text(text), None) => text.as_bytes().to_vec(),
            (Message::Binary(bytes), Some(opener)) => opener.unwrap_next(&bytes).map_err(|e| refused(e.into()))?,
            (Message::Binary(bytes), None) => {
                let key = self.signing.decryption_key();
                let (op, end) = unwrap(key, Exchange::Stream, &bytes, &mut UnwrapErr(getrandom::SysRng))
                    .map_err(|e| refused(e.into()))?;
                let (opener, sealer) = end.split();
                self.opener = Some(opener);
                // The sink has closed only once the connection has ended, when nothing is sent anyway.
                if let Some(handoff) = self.handoff.take() {
                    let _ = handoff.send(sealer);
                }
                op
            }
            _ => return Ok(None),
        };
        if bytes.len() > self.max_op_bytes {
            return Err(TOO_LONG);
        }
        String::from_utf8(bytes).map(Some).map_err(|_| NOT_TEXT)
    }
}

/// Returns the reason a connection closes for a wrapped message that did not open, with the cause logged.
fn refused(cause: anyhow::Error) -> &'static str {
    debug!("closing a stream connection whose wrapped message did not open: {cause}");
    DOES_NOT_OPEN
}

#[cfg(test)]
mod tests;
