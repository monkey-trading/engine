//! The alert for a due senior notes redemption that house cash cannot pay, from `V95`.

use engine_core::notes::HeldRedemption;
use tracing::{info, warn};

/// The alert's state: whether an episode may be open, and the ticket whose page it is. Every ticket behind a held one
/// waits for it, so the alert pages when a ticket is first held and resolves when it is paid or another is held, which
/// is one episode for each held ticket. A new process holds an episode open without a ticket, since one may be from
/// before a restart: a head held then pages again, which the router takes as a repeat, and no head held resolves it.
pub(in crate::sequencer) struct NotesAlert {
    open: bool,
    ticket: Option<u64>,
}

impl Default for NotesAlert {
    fn default() -> Self {
        Self { open: true, ticket: None }
    }
}

impl NotesAlert {
    /// Takes the queue's head after a command: raises `notes_redemption_held` the first time `held` names a ticket,
    /// with the shortfall at that time in the message, pages nothing more however many commands find it still
    /// unpaid, and resolves the episode once no ticket is held, or a later one is.
    pub(in crate::sequencer) fn note(&mut self, held: Option<HeldRedemption>) {
        let Some(held) = held else {
            if std::mem::take(&mut self.open) {
                info!(alert_resolved = "notes_redemption_held", "no due senior notes redemption waits for house cash");
            }
            self.ticket = None;
            return;
        };
        if self.ticket == Some(held.ticket) {
            return;
        }
        if self.open && self.ticket.is_some() {
            info!(alert_resolved = "notes_redemption_held", "the redemption is paid, and the next one waits");
        }
        (self.open, self.ticket) = (true, Some(held.ticket));
        warn!(
            alert = "notes_redemption_held",
            "senior notes redemption {} of {} is due {} and pays {} USD, {} USD more than house cash can pay: every \
             redemption behind it waits until house cash covers it",
            held.ticket,
            held.account,
            held.due,
            held.owed,
            held.owed - held.available,
        );
    }
}
