//! This module reads what the checked copy holds at a suspect's seq, in the same way as the voters read it.
//!
//! The copy holds the command at the seq. The copy's listings give the market an asset class at the seq. That class
//! selects the tolerance that the voters judge the quote by.
//!
//! # When the copy is read again
//!
//! A suspect that no challenge has taken is held to the copy at every poll. Its command and class are read again
//! whenever the copy's checked mark differs from the one under which they last held. A copy that is set aside and
//! replaced has another mark, and so has a copy that is checked again. The first read after a start also reads them
//! again.
//!
//! The command and class are also read again at these points:
//!
//! - before the suspect is first paged;
//! - before every challenge;
//! - before any check ends the suspect (`decided`). The check waits, and the suspect stays stored, while the copy
//!   cannot say.
//!
//! A suspect whose market the copy gives another class is judged again under that class.
//!
//! This module only reads the copy at a suspect's seq. The read of the copy for its quotes is in `tail`.

use std::collections::BTreeSet;

use engine_core::types::AssetClass;
use tracing::info;

use crate::vote::copy::{Held, checked, held_at};
use crate::vote::decide::held;
use crate::watch::quotes::check::{self, Deferred, Rebased, Rules, Suspect};
use crate::watch::quotes::checker::Checker;
use crate::watch::quotes::checker::settle::Fate;
use crate::watch::quotes::checker::suspects::{Quoted, quoted};

/// What the checked copy holds at a suspect's seq.
pub(super) enum Copied {
    /// The copy's command at the seq holds the quote, and its listings give the market the suspect's class.
    Holds,
    /// The copy is not checked, has not reached the seq, or the read of its listings has not passed it.
    Waits,
    /// The copy's listings give the market another class. The suspect is judged again under that class.
    Reclassed,
    /// The suspect cannot be false as the voters read the copy, for the reason given. The command holds no such quote,
    /// no listing gives the market a class, or the record puts the quote within the class's tolerance.
    Gone(String),
}

impl Checker {
    /// Returns what the checked copy holds at `suspect`'s seq, under the suspect's own rule set `rules`. Reads the copy
    /// again when `fresh` is set. Otherwise, reads it again only when the copy's mark differs from the one under which
    /// the copy last held the quote and the class.
    /// Error cases:
    /// - The copy or its mark cannot be read.
    pub(super) fn copied(&mut self, suspect: &mut Suspect, fresh: bool, rules: &Rules) -> anyhow::Result<Copied> {
        let key = quoted(suspect);
        if !fresh
            && let Some(generation) = checked(&self.copy)?
            && self.held.get(&key) == Some(&generation)
        {
            return Ok(Copied::Holds);
        }
        let (command, generation) = match held_at(&self.copy, suspect.seq)? {
            Held::Unchecked | Held::Lacks(_) => return Ok(Copied::Waits),
            Held::Command(command, generation) => (command, generation),
        };
        if held(&command, &suspect.named()).is_none() {
            return Ok(Copied::Gone(format!("the checked copy's command {} holds no such quote", suspect.seq)));
        }
        let Some(class) = self.tail.class_of(generation, suspect.market, suspect.seq) else { return Ok(Copied::Waits) };
        let Some(class) = class else {
            return Ok(Copied::Gone(format!(
                "no listing the checked copy holds at or before command {} gives market {} an asset class",
                suspect.seq, suspect.market
            )));
        };
        if class != suspect.class {
            return Ok(self.reclass(suspect, rules, class));
        }
        self.held.insert(key, generation);
        Ok(Copied::Holds)
    }

    /// Returns what the checked copy holds at `suspect`'s seq, read afresh in the same way as `copied` reads it.
    /// Changes nothing. Returns `Some(Ok(()))` when the command holds the quote and the listings give the market the
    /// suspect's class. Returns `Some(Err(why))` when either does not. Returns `None` while the copy cannot say.
    /// Error cases:
    /// - The copy or its mark cannot be read.
    pub(super) fn copy_says(&self, suspect: &Suspect) -> anyhow::Result<Option<Result<(), String>>> {
        let (command, generation) = match held_at(&self.copy, suspect.seq)? {
            Held::Unchecked | Held::Lacks(_) => return Ok(None),
            Held::Command(command, generation) => (command, generation),
        };
        if held(&command, &suspect.named()).is_none() {
            return Ok(Some(Err(format!("the checked copy's command {} holds no such quote", suspect.seq))));
        }
        Ok(match self.tail.class_of(generation, suspect.market, suspect.seq) {
            None => None,
            Some(Some(class)) if class == suspect.class => Some(Ok(())),
            Some(class) => Some(Err(format!(
                "the checked copy gives market {} the class {class:?} at command {}, not {:?}",
                suspect.market, suspect.seq, suspect.class
            ))),
        })
    }

    /// Returns the fate of `suspect`, under its own rule set `rules`, once a check under its class finds that it should
    /// end, for the reason `how`. The class that the current copy gives its market at its seq decides the fate:
    ///
    /// - Where the copy gives the suspect's class, the suspect ends for `how`. A suspect whose published history could
    ///   not judge it (`Progress::unjudged`) then counts as unchecked. A suspect ends once, so its quote counts once.
    /// - Where the copy gives another class, the suspect is judged again under that class, and stays stored.
    /// - Where the copy holds no such quote, or gives no class, the suspect ends for the reason that the copy gives.
    ///
    /// While the class cannot be read, the check is stored in the suspect's progress with the rule set it was made
    /// under (`Progress::ends`). The suspect then goes no further until the check is decided, or until the rule set
    /// moves, which drops the check. No suspect ends on a check under a class that the copy does not give it, or under
    /// a rule set that is not current.
    /// Error cases:
    /// - The copy or its mark cannot be read. The check is then stored too.
    pub(super) fn decided(&mut self, suspect: &mut Suspect, rules: &Rules, how: String) -> anyhow::Result<Fate> {
        let copied = match self.copied(suspect, false, rules) {
            Ok(copied) => copied,
            Err(e) => {
                suspect.progress.ends = Some(Deferred { rules: rules.version, how });
                return Err(e);
            }
        };
        Ok(match copied {
            Copied::Holds => {
                if suspect.progress.unjudged {
                    self.suspect_unchecked(suspect);
                }
                Fate::End(how)
            }
            Copied::Gone(why) => Fate::End(why),
            Copied::Waits => {
                suspect.progress.ends = Some(Deferred { rules: rules.version, how });
                Fate::Keep
            }
            Copied::Reclassed => Fate::Keep,
        })
    }

    /// Judges `suspect` again under `class`, which the checked copy gives its market at its seq, by `rules`. Returns
    /// `Copied::Gone` when the record puts the quote within the new tolerance. Also returns `Copied::Gone` when the
    /// record cannot judge the quote. The quote then counts as unchecked. Returns `Copied::Reclassed` otherwise.
    fn reclass(&self, suspect: &mut Suspect, rules: &Rules, class: AssetClass) -> Copied {
        let was = suspect.class;
        let rebased = check::reclass(&self.record.lock().expect("the record's lock"), suspect, rules, class);
        info!(
            seq = suspect.seq,
            market = suspect.market,
            source = suspect.source,
            "the checked copy gives market {} the class {class:?} at command {}, not {was:?}: the quote is judged again \
             under its tolerance of {} bps",
            suspect.market,
            suspect.seq,
            suspect.tolerance_bps
        );
        match rebased {
            Rebased::Inside => {
                Copied::Gone(format!("under the class {class:?} the quote lies within the watcher's record"))
            }
            Rebased::Unjudged => Copied::Gone(self.unjudged(suspect, rules)),
            Rebased::Moved | Rebased::Unchanged => Copied::Reclassed,
        }
    }

    /// Forgets the reads of the quotes that no suspect names.
    pub(super) fn forget_reads(&mut self) {
        let named: BTreeSet<Quoted> = self.suspects.iter().map(quoted).collect();
        self.held.retain(|key, _| named.contains(key));
    }
}
