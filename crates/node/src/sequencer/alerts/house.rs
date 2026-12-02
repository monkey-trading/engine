//! The alerts that read the house's state after each command.

use engine_core::Fixed;

use crate::sequencer::Sequencer;

impl Sequencer {
    /// Takes the house's state after a command: house NAV below zero, from `V62` its loss over the trailing day, and
    /// from `V95` a due senior notes redemption that house cash cannot pay.
    pub(in crate::sequencer) fn note_house_alerts(&mut self) {
        self.deficit.note(self.engine.house_nav());
        self.loss.note(self.engine.house_loss_level(), || self.engine.house_loss().map_or(Fixed::ZERO, |r| r.loss));
        self.notes_alert.note(self.engine.notes_redemption_held());
    }
}
