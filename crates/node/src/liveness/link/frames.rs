//! The v2 frames the operator's stream carried, for a reader that keeps them as evidence: one that asks for them has
//! the follower open its stream with `version=2`, so every frame names the history it comes from, and is sent each
//! frame a chain point signs on both halves of the enclave's signature, whether the point is the frame itself or a bare
//! point over it. A stream that cannot carry them, as
//! from an operator on a release from before them, which refuses `version`, or one that names no history yet, as
//! before its start check, which closes a v2 stream at once, has the follower follow on version 1 for `RETRY` before it
//! asks again, so the copy keeps up meanwhile.

use std::sync::PoisonError;
use std::time::{Duration, Instant};

use tracing::warn;

use crate::liveness::link::Copy;

/// How long a follower whose stream could not carry v2 frames follows on version 1 before it asks for them again.
const RETRY: Duration = Duration::from_secs(600);

/// A v2 frame a chain point signs: the history it names, its inner hash (`engine_wire::frame_inner`) and its two halves,
/// the ECDSA one in hex as the frame carries it and the ML-DSA one in base64, from the frame or from a bare chain point
/// over it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct KeptFrame {
    pub head: engine_wire::Head,
    pub inner: [u8; 32],
    pub sig: String,
    pub pq: String,
}

/// Where the frames go, and until when the follower asks for none.
#[derive(Debug, Default)]
pub(super) struct Frames {
    reader: Option<tokio::sync::mpsc::UnboundedSender<KeptFrame>>,
    paused_until: Option<Instant>,
}

impl Copy {
    /// Has the follower open its stream for v2 frames from its next stint on, and sends each frame it verifies that a
    /// chain point signs, the frame itself or a bare point over it, to the returned receiver.
    pub(crate) fn deliver_frames(&self) -> tokio::sync::mpsc::UnboundedReceiver<KeptFrame> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        self.0.lock().unwrap_or_else(PoisonError::into_inner).frames.reader = Some(sender);
        receiver
    }

    /// Whether a reader asked for v2 frames and no stream has failed to carry them within `RETRY`, so the follower
    /// opens its stream with `version=2`.
    pub(crate) fn wants_frames(&self) -> bool {
        let frames = &self.0.lock().unwrap_or_else(PoisonError::into_inner).frames;
        frames.reader.is_some() && frames.paused_until.is_none_or(|until| Instant::now() >= until)
    }

    /// Has the follower follow on version 1 for `RETRY`, after a stream that could not carry v2 frames: `why`.
    pub(crate) fn pause_frames(&self, why: &str) {
        warn!("the operator's stream carries no v2 frames ({why}): following on version 1 for {RETRY:?}");
        self.0.lock().unwrap_or_else(PoisonError::into_inner).frames.paused_until = Some(Instant::now() + RETRY);
    }

    /// Sends `frame` to the reader of v2 frames, if any.
    pub(crate) fn frame(&self, frame: KeptFrame) {
        if let Some(reader) = &self.0.lock().unwrap_or_else(PoisonError::into_inner).frames.reader {
            let _ = reader.send(frame);
        }
    }
}
