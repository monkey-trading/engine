//! The signed heads the operator's stream carried: the newest, which the liveness caller relays, and every one,
//! for a reader that keeps them all.

use std::sync::PoisonError;

use crate::liveness::link::{Copy, CopyState};
use crate::log_heads::SignedHead;

impl CopyState {
    /// Sends `head` to the reader of every head, if any, and keeps it as the newest unless an earlier or equal one
    /// of its epoch already is; whether it is now the newest.
    pub(super) fn keep_signed(&mut self, head: SignedHead) -> bool {
        if let Some(delivered) = &self.delivered {
            let _ = delivered.send(head.clone());
        }
        // The followed enclave's heads only: another epoch than the held one is the one in effect now.
        let newer = self.signed.as_ref().is_none_or(|held| {
            head.epoch != held.epoch
                || (head.head.head.seq, head.head.signed_at) > (held.head.head.seq, held.head.signed_at)
        });
        if newer {
            self.signed = Some(head);
        }
        newer
    }
}

impl Copy {
    /// Has every signed head the stream carries from here on sent to the returned receiver, each as it arrives, the
    /// ones `signed_head` keeps no more of than the newest included.
    pub(crate) fn deliver_heads(&self) -> tokio::sync::mpsc::UnboundedReceiver<SignedHead> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        self.0.lock().unwrap_or_else(PoisonError::into_inner).delivered = Some(sender);
        receiver
    }
}
