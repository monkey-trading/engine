//! What the checked copy holds at a suspect's seq, read as the voters read it. A suspect no challenge has taken is held
//! to the copy at every poll: its command is read again whenever the copy's checked mark is not the one under which it
//! last held the quote, since a copy set aside and replaced, or checked again, has another; and it is read again before
//! the suspect is first paged and before every challenge.

use std::collections::BTreeSet;

use crate::vote::copy::{Held, checked, held_at};
use crate::vote::decide::held;
use crate::watch::quotes::check::Suspect;
use crate::watch::quotes::checker::Checker;
use crate::watch::quotes::checker::suspects::{Quoted, quoted};

/// What the checked copy holds at a suspect's seq.
pub(super) enum Copied {
    /// Its command there holds the quote.
    Holds,
    /// The copy is not checked, or has not reached the seq.
    Waits,
    /// Its command there holds no such quote.
    Other,
}

impl Checker {
    /// What the checked copy holds at `suspect`'s seq: read again when `fresh` is set, else only when the copy's mark is
    /// not the one under which it last held the quote.
    /// Error cases:
    /// - the copy or its mark cannot be read
    pub(super) fn copied(&mut self, suspect: &Suspect, fresh: bool) -> anyhow::Result<Copied> {
        let key = quoted(suspect);
        if !fresh
            && let Some(generation) = checked(&self.copy)?
            && self.held.get(&key) == Some(&generation)
        {
            return Ok(Copied::Holds);
        }
        Ok(match held_at(&self.copy, suspect.seq)? {
            Held::Unchecked | Held::Lacks(_) => Copied::Waits,
            Held::Command(command, generation) if held(&command, &suspect.named()).is_some() => {
                self.held.insert(key, generation);
                Copied::Holds
            }
            Held::Command(..) => Copied::Other,
        })
    }

    /// Forgets the reads of the quotes no suspect names any longer.
    pub(super) fn forget_reads(&mut self) {
        let named: BTreeSet<Quoted> = self.suspects.iter().map(quoted).collect();
        self.held.retain(|key, _| named.contains(key));
    }
}
