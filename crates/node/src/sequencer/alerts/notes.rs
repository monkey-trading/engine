//! The alert for a due senior notes redemption that house cash cannot pay, from `V95`.

use engine_core::notes::HeldRedemption;
use tracing::{info, warn};

/// The ticket at the head of the redemption queue whose alert is open in this process, if any. Every ticket behind a
/// held one waits for it, and a ticket is paid only when house cash covers it, so each held ticket is one episode: it
/// resolves when the ticket is paid, or when the head is no longer held. A new process holds none open, so a head
/// still held after a restart raises its alert again, which the router takes as a repeat.
#[derive(Default)]
pub(in crate::sequencer) struct NotesAlert {
    open: Option<u64>,
}

impl NotesAlert {
    /// Takes the queue's head after a command: raises `notes_redemption_held` the first time `held` names a ticket,
    /// with the ticket as its episode and the amount it is short of in the message, and resolves the episode once no
    /// ticket is held or a later one is, so one page covers a ticket however many commands find it still unpaid.
    pub(in crate::sequencer) fn note(&mut self, held: Option<HeldRedemption>) {
        let Some(held) = held else {
            if let Some(ticket) = self.open.take() {
                info!(alert_resolved = "notes_redemption_held", ticket, "the redemption is paid or no longer held");
            }
            return;
        };
        if self.open == Some(held.ticket) {
            return;
        }
        if let Some(ticket) = self.open.replace(held.ticket) {
            info!(alert_resolved = "notes_redemption_held", ticket, "the redemption is paid or no longer held");
        }
        warn!(
            alert = "notes_redemption_held",
            ticket = held.ticket,
            "the senior notes redemption of {} due at {} pays {} USD, {} USD more than house cash can pay: every \
             redemption behind it waits until house cash covers it",
            held.account,
            held.due,
            held.owed,
            held.owed - held.available,
        );
    }
}
