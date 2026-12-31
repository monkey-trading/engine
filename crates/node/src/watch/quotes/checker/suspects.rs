//! This module stores the quotes that the record found outside, until each settles.
//!
//! The suspects are keyed by the quote that each names, so finding a quote again is a lookup. At most `MAX_PER_SOURCE`
//! suspects, 64, are stored for one market and source. At most `MAX_SUSPECTS`, 10,000, are stored in all, whatever the
//! log holds.
//!
//! # Which suspects a cap keeps
//!
//! Past a cap, the suspects furthest outside the record are kept. A quote further outside takes the place of the stored
//! suspect nearest the record's edge. Quotes logged just past the tolerance therefore cannot crowd out a quote far
//! outside it. The distance is measured in trillionths of the nearer end of the record's range (`check::outside`), so
//! quotes a fraction of a basis point apart rank apart.
//!
//! Two kinds of suspect never give up their place:
//!
//! - A suspect that its published history confirmed outside ranks above every unconfirmed one. A new quote, which no
//!   history has confirmed, therefore never takes its place.
//! - A suspect that a challenge stands for keeps its place. So does a suspect that the watcher's own challenge may
//!   stand for.
//!
//! The quote let go in either case is counted as unchecked. Its market and source page `watch_quotes_dropped`
//! (`alerts`).
//!
//! This module does not decide when a suspect settles. The checker's `settle` module does that.

use std::collections::{BTreeMap, BTreeSet, btree_map};

use engine_core::types::MarketId;

use crate::watch::quotes::check::{Suspect, outside};

/// The most suspects stored for one market and source, 64.
pub(crate) const MAX_PER_SOURCE: usize = 64;
/// The most suspects stored in all, 10,000.
pub(crate) const MAX_SUSPECTS: usize = 10_000;

/// A suspect's quote, given by its seq, market, source, mid, time and contract, as a challenge names it.
pub(crate) type Quoted = (u64, MarketId, String, String, u64, Option<String>);

/// How a suspect ranks for its place. The first part is whether its published history confirmed it outside. The second
/// part is how far outside the record it lies (`check::outside`).
type Rank = (bool, i128);

/// A suspect's place, ordered by its rank and then by its quote.
type Place = (Rank, Quoted);

/// What happened to a quote found outside.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Added {
    /// The quote is stored.
    New,
    /// The quote was already stored.
    Known,
    /// The quote is stored in the place of the suspect given, which lay nearer the record's edge.
    Displaced(Box<Suspect>),
    /// The quote is not stored. A cap is reached, and no suspect that may give up its place lies nearer the record's
    /// edge.
    Full,
}

/// The suspects, by the quote that each names. They are also ordered by how far outside each lies, for each market and
/// source and in all.
#[derive(Debug, Default)]
pub(crate) struct Suspects {
    by_quote: BTreeMap<Quoted, Suspect>,
    /// Each market and source's suspects, nearest the record's edge first.
    per_source: BTreeMap<(MarketId, String), BTreeSet<Place>>,
    /// Every suspect, nearest the record's edge first.
    nearest: BTreeSet<Place>,
}

impl Suspects {
    /// Returns the suspects of `list`, in the form that a stored file holds them.
    pub(super) fn of(list: Vec<Suspect>) -> Self {
        let mut suspects = Self::default();
        suspects.restore(list);
        suspects
    }

    /// Stores `suspect` unless its quote is already stored. Past a cap, stores it only in the place of a suspect nearer
    /// the record's edge that may give up its place.
    pub(super) fn add(&mut self, suspect: Suspect) -> Added {
        let key = quoted(&suspect);
        if self.by_quote.contains_key(&key) {
            return Added::Known;
        }
        let rank = rank(&suspect);
        let source = (suspect.market, suspect.source.clone());
        let mut displaced = None;
        if let Some(group) = self.per_source.get(&source)
            && group.len() >= MAX_PER_SOURCE
        {
            let Some((_, nearer)) = self.displaceable(group, rank) else { return Added::Full };
            displaced = self.remove(&nearer);
        }
        // A place given up within the market and source also leaves room in the total.
        if self.by_quote.len() >= MAX_SUSPECTS {
            let Some((_, nearer)) = self.displaceable(&self.nearest, rank) else { return Added::Full };
            displaced = self.remove(&nearer);
        }
        self.insert(key, rank, suspect);
        displaced.map_or(Added::New, |suspect| Added::Displaced(Box::new(suspect)))
    }

    /// Returns the place, among `places`, of the lowest-ranked suspect that ranks below `rank` and may give up its
    /// place. A suspect may give up its place when no challenge stands for it, and the watcher's own challenge cannot
    /// stand for it. Returns `None` when no such suspect exists.
    fn displaceable(&self, places: &BTreeSet<Place>, rank: Rank) -> Option<Place> {
        let movable = |key: &Quoted| {
            self.by_quote.get(key).is_some_and(|suspect| {
                let progress = &suspect.progress;
                progress.taken_since.is_none() && progress.landed.is_none() && progress.challenges_before.is_none()
            })
        };
        places.iter().take_while(|(lower, _)| *lower < rank).find(|(_, key)| movable(key)).cloned()
    }

    /// Returns every suspect, ordered by its quote's seq first.
    pub(crate) fn iter(&self) -> btree_map::Values<'_, Quoted, Suspect> {
        self.by_quote.values()
    }

    /// Returns the suspect of the quote `key`.
    pub(super) fn get(&self, key: &Quoted) -> Option<&Suspect> {
        self.by_quote.get(key)
    }

    /// Returns the suspect of the quote `key`, for a change. The change must leave the suspect's mid, record and
    /// history as they are, because they rank the suspect.
    pub(super) fn get_mut(&mut self, key: &Quoted) -> Option<&mut Suspect> {
        self.by_quote.get_mut(key)
    }

    /// Removes and returns every suspect, ordered by its quote's seq first.
    pub(super) fn take(&mut self) -> Vec<Suspect> {
        self.per_source.clear();
        self.nearest.clear();
        std::mem::take(&mut self.by_quote).into_values().collect()
    }

    /// Puts back `suspects`, which `take` removed. Each suspect is placed again by its record, which its step may have
    /// moved.
    pub(super) fn restore(&mut self, suspects: impl IntoIterator<Item = Suspect>) {
        for suspect in suspects {
            let key = quoted(&suspect);
            self.remove(&key);
            self.insert(key, rank(&suspect), suspect);
        }
    }

    /// Withdraws every suspect's refusal, which does not rank the suspect. Returns whether any suspect's `refused` flag
    /// was set.
    pub(super) fn withdraw_refusals(&mut self) -> bool {
        let mut withdrawn = false;
        for suspect in self.by_quote.values_mut() {
            withdrawn |= std::mem::replace(&mut suspect.progress.refused, false);
        }
        withdrawn
    }

    /// Returns every suspect, in the form that the stored file holds them.
    pub(super) fn listed(&self) -> Vec<Suspect> {
        self.by_quote.values().cloned().collect()
    }

    /// Returns whether the quote `key` is stored.
    pub(super) fn contains(&self, key: &Quoted) -> bool {
        self.by_quote.contains_key(key)
    }

    /// Stores `suspect`, of the quote `key`, at `rank`.
    fn insert(&mut self, key: Quoted, rank: Rank, suspect: Suspect) {
        let source = (suspect.market, suspect.source.clone());
        self.per_source.entry(source).or_default().insert((rank, key.clone()));
        self.nearest.insert((rank, key.clone()));
        self.by_quote.insert(key, suspect);
    }

    /// Removes and returns the suspect of the quote `key`, when it is stored.
    fn remove(&mut self, key: &Quoted) -> Option<Suspect> {
        let suspect = self.by_quote.remove(key)?;
        let place = (rank(&suspect), key.clone());
        let source = (suspect.market, suspect.source.clone());
        if let Some(group) = self.per_source.get_mut(&source) {
            group.remove(&place);
            if group.is_empty() {
                self.per_source.remove(&source);
            }
        }
        self.nearest.remove(&place);
        Some(suspect)
    }
}

#[cfg(test)]
impl Suspects {
    /// Stores `suspect`, as a test sets it.
    pub(super) fn push(&mut self, suspect: Suspect) {
        self.restore([suspect]);
    }

    /// Stores each of `suspects`, as a test sets them.
    pub(super) fn extend(&mut self, suspects: impl IntoIterator<Item = Suspect>) {
        self.restore(suspects);
    }

    /// Returns how many suspects are stored.
    pub(super) fn len(&self) -> usize {
        self.by_quote.len()
    }

    /// Returns whether no suspect is stored.
    pub(super) fn is_empty(&self) -> bool {
        self.by_quote.is_empty()
    }
}

#[cfg(test)]
impl std::ops::Index<usize> for Suspects {
    type Output = Suspect;

    /// Returns the suspect at `place`, in the order of its quote's seq first.
    fn index(&self, place: usize) -> &Suspect {
        self.by_quote.values().nth(place).expect("a suspect at that place")
    }
}

/// Returns `suspect`'s rank.
fn rank(suspect: &Suspect) -> Rank {
    (suspect.progress.history.is_some(), outside(suspect))
}

/// Returns `suspect`'s quote, as the suspects are keyed.
pub(super) fn quoted(suspect: &Suspect) -> Quoted {
    let named = suspect.named();
    (named.seq, named.market, named.source, named.mid, named.ts, suspect.contract.clone())
}
