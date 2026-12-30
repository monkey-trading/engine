//! The quotes the record found outside, kept until each settles, by the quote each names, so a quote found again is a
//! lookup. At most `MAX_PER_SOURCE` are kept of one market and source and `MAX_SUSPECTS` in all, whatever the log
//! holds: one challenge upheld strikes its checkpoint's whole epoch, so a few of a market and source are enough to
//! challenge a source that lies, and a quote past the cap is counted unchecked.

use std::collections::{BTreeMap, btree_map};

use engine_core::types::MarketId;

use crate::watch::quotes::check::Suspect;

/// The most suspects kept of one market and source.
pub(super) const MAX_PER_SOURCE: usize = 64;
/// The most suspects kept in all.
pub(super) const MAX_SUSPECTS: usize = 10_000;

/// A suspect's quote by its seq, market, source, mid, time and contract, as a challenge names it.
pub(super) type Quoted = (u64, MarketId, String, String, u64, Option<String>);

/// What became of a quote found outside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Added {
    /// It is kept from now on.
    New,
    /// It was kept already.
    Known,
    /// It is not kept: the cap of its market and source, or of all, is reached.
    Full,
}

/// The suspects, by the quote each names, and how many of each market and source.
#[derive(Debug, Default)]
pub(crate) struct Suspects {
    by_quote: BTreeMap<Quoted, Suspect>,
    per_source: BTreeMap<(MarketId, String), usize>,
}

impl Suspects {
    /// The suspects of `list`, as a kept file holds them.
    pub(super) fn of(list: Vec<Suspect>) -> Self {
        let mut suspects = Self::default();
        suspects.restore(list);
        suspects
    }

    /// Keeps `suspect` unless its quote is kept already or a cap is reached.
    pub(super) fn add(&mut self, suspect: Suspect) -> Added {
        let key = quoted(&suspect);
        if self.by_quote.contains_key(&key) {
            return Added::Known;
        }
        let source = (suspect.market, suspect.source.clone());
        let of_source = self.per_source.get(&source).copied().unwrap_or(0);
        if of_source >= MAX_PER_SOURCE || self.by_quote.len() >= MAX_SUSPECTS {
            return Added::Full;
        }
        self.per_source.insert(source, of_source + 1);
        self.by_quote.insert(key, suspect);
        Added::New
    }

    /// Every suspect, by its quote's seq first.
    pub(crate) fn iter(&self) -> btree_map::Values<'_, Quoted, Suspect> {
        self.by_quote.values()
    }

    /// The suspect of the quote `key`.
    pub(super) fn get_mut(&mut self, key: &Quoted) -> Option<&mut Suspect> {
        self.by_quote.get_mut(key)
    }

    /// Takes every suspect out, by its quote's seq first.
    pub(super) fn take(&mut self) -> Vec<Suspect> {
        self.per_source.clear();
        std::mem::take(&mut self.by_quote).into_values().collect()
    }

    /// Puts `suspects`, taken out, back.
    pub(super) fn restore(&mut self, suspects: impl IntoIterator<Item = Suspect>) {
        for suspect in suspects {
            let source = (suspect.market, suspect.source.clone());
            if self.by_quote.insert(quoted(&suspect), suspect).is_none() {
                *self.per_source.entry(source).or_default() += 1;
            }
        }
    }

    /// Every suspect, as the kept file holds them.
    pub(super) fn listed(&self) -> Vec<Suspect> {
        self.by_quote.values().cloned().collect()
    }
}

#[cfg(test)]
impl Suspects {
    /// Keeps `suspect`, as a test sets it.
    pub(super) fn push(&mut self, suspect: Suspect) {
        self.restore([suspect]);
    }

    /// Keeps each of `suspects`, as a test sets them.
    pub(super) fn extend(&mut self, suspects: impl IntoIterator<Item = Suspect>) {
        self.restore(suspects);
    }

    /// How many are kept.
    pub(super) fn len(&self) -> usize {
        self.by_quote.len()
    }

    /// Whether none is kept.
    pub(super) fn is_empty(&self) -> bool {
        self.by_quote.is_empty()
    }
}

#[cfg(test)]
impl std::ops::Index<usize> for Suspects {
    type Output = Suspect;

    /// The suspect at `place`, by its quote's seq first.
    fn index(&self, place: usize) -> &Suspect {
        self.by_quote.values().nth(place).expect("a suspect at that place")
    }
}

/// `suspect`'s quote, as the suspects are keyed.
pub(super) fn quoted(suspect: &Suspect) -> Quoted {
    let named = suspect.named();
    (named.seq, named.market, named.source, named.mid, named.ts, suspect.contract.clone())
}
