//! What the checked copy holds at a suspect's seq, read as the voters read it: the command there, and the asset class
//! the copy's listings give the market at the seq, which picks the tolerance the voters judge the quote by. A suspect no
//! challenge has taken is held to the copy at every poll: its command and class are read again whenever the copy's
//! checked mark is not the one under which they last held, since a copy set aside and replaced, or checked again, has
//! another, as has the first read after a start; and they are read again before the suspect is first paged and before
//! every challenge, and before any check ends it (`decided`), which waits, kept, while the copy cannot say. A suspect
//! whose class the copy gives another is judged again under it.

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
    /// Its command there holds the quote, and its listings give the market the suspect's class.
    Holds,
    /// The copy is not checked, has not reached the seq, or the read of its listings has not passed it.
    Waits,
    /// Its listings give the market another class, under which the suspect is judged again.
    Reclassed,
    /// The suspect cannot be false as the voters read the copy, as said: its command holds no such quote, no listing
    /// gives the market a class, or the record puts the quote within the class's tolerance.
    Gone(String),
}

impl Checker {
    /// What the checked copy holds at `suspect`'s seq, its own rule set `rules`: read again when `fresh` is set, else
    /// only when the copy's mark is not the one under which it last held the quote and the class.
    /// Error cases:
    /// - the copy or its mark cannot be read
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

    /// What the checked copy holds at `suspect`'s seq, read afresh as `copied` reads it, changing nothing: whether its
    /// command holds the quote and its listings give the market the suspect's class, none while the copy cannot say,
    /// else why not.
    /// Error cases:
    /// - the copy or its mark cannot be read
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

    /// The fate of `suspect`, its own rule set `rules`, once a check under its class finds it should end as `how`, as
    /// the class the current copy gives its market at its seq allows: ended where the copy gives that class, judged
    /// again under another, and let go as the copy says where it holds no such quote or gives no class. While the class
    /// cannot be read, the check is kept in its progress with the rule set it was made under (`Progress::ends`), and
    /// the suspect goes no further until it is decided or the rule set moves, which drops it. No suspect ends on a
    /// check under a class the copy no longer gives it, or under a rule set no longer current.
    /// Error cases:
    /// - the copy or its mark cannot be read, which keeps the check too
    pub(super) fn decided(&mut self, suspect: &mut Suspect, rules: &Rules, how: String) -> anyhow::Result<Fate> {
        let copied = match self.copied(suspect, false, rules) {
            Ok(copied) => copied,
            Err(e) => {
                suspect.progress.ends = Some(Deferred { rules: rules.version, how });
                return Err(e);
            }
        };
        Ok(match copied {
            Copied::Holds => Fate::End(how),
            Copied::Gone(why) => Fate::End(why),
            Copied::Waits => {
                suspect.progress.ends = Some(Deferred { rules: rules.version, how });
                Fate::Keep
            }
            Copied::Reclassed => Fate::Keep,
        })
    }

    /// Judges `suspect` again under `class`, which the checked copy gives its market at its seq, by `rules`.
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
            Rebased::Moved | Rebased::Unchanged => Copied::Reclassed,
        }
    }

    /// Forgets the reads of the quotes no suspect names any longer.
    pub(super) fn forget_reads(&mut self) {
        let named: BTreeSet<Quoted> = self.suspects.iter().map(quoted).collect();
        self.held.retain(|key, _| named.contains(key));
    }
}
