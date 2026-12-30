//! The quotes the record found outside, kept until each settles, by the quote each names, so a quote found again is a
//! lookup. At most `MAX_PER_SOURCE` are kept of one market and source and `MAX_SUSPECTS` in all, whatever the log
//! holds. Past a cap, the suspects furthest outside the record are kept: a quote further outside takes the place of the
//! kept one nearest the record's edge, so quotes logged just past the tolerance cannot crowd out one far outside it.
//! A suspect its published history confirmed outside ranks above every unconfirmed one, so a new quote, which no
//! history has confirmed, never takes its place; and a suspect a challenge stands for, or the watcher's own challenge
//! may, keeps its place. The quote let go either way is counted unchecked, and its market and source pages
//! `watch_quotes_dropped` (`alerts`).

use std::collections::{BTreeMap, BTreeSet, btree_map};

use engine_core::types::MarketId;

use crate::watch::quotes::check::{Suspect, outside};

/// The most suspects kept of one market and source.
pub(crate) const MAX_PER_SOURCE: usize = 64;
/// The most suspects kept in all.
pub(crate) const MAX_SUSPECTS: usize = 10_000;

/// A suspect's quote by its seq, market, source, mid, time and contract, as a challenge names it.
pub(crate) type Quoted = (u64, MarketId, String, String, u64, Option<String>);

/// How a suspect ranks for its place: whether its published history confirmed it outside, then how far outside the
/// record it lies (`check::outside`).
type Rank = (bool, i128);

/// A suspect's place in the order of its rank, then its quote.
type Place = (Rank, Quoted);

/// What became of a quote found outside.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Added {
    /// It is kept from now on.
    New,
    /// It was kept already.
    Known,
    /// It is kept from now on, in the place of the suspect given, which lay nearer the record's edge.
    Displaced(Box<Suspect>),
    /// It is not kept: a cap is reached, and no suspect that may give up its place lies nearer the record's edge.
    Full,
}

/// The suspects, by the quote each names, and in the order of how far outside each lies, of each market and source
/// and in all.
#[derive(Debug, Default)]
pub(crate) struct Suspects {
    by_quote: BTreeMap<Quoted, Suspect>,
    /// Each market and source's suspects, nearest the record's edge first.
    per_source: BTreeMap<(MarketId, String), BTreeSet<Place>>,
    /// Every suspect, nearest the record's edge first.
    nearest: BTreeSet<Place>,
}

impl Suspects {
    /// The suspects of `list`, as a kept file holds them.
    pub(super) fn of(list: Vec<Suspect>) -> Self {
        let mut suspects = Self::default();
        suspects.restore(list);
        suspects
    }

    /// Keeps `suspect` unless its quote is kept already; past a cap, only in the place of a suspect nearer the record's
    /// edge that may give it up.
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
        // A place given up within the market and source leaves room in all.
        if self.by_quote.len() >= MAX_SUSPECTS {
            let Some((_, nearer)) = self.displaceable(&self.nearest, rank) else { return Added::Full };
            displaced = self.remove(&nearer);
        }
        self.insert(key, rank, suspect);
        displaced.map_or(Added::New, |suspect| Added::Displaced(Box::new(suspect)))
    }

    /// The place, among `places`, of the lowest-ranked suspect that ranks below `rank` and may give up its place: one no
    /// challenge stands for, and that the watcher's own challenge may not.
    fn displaceable(&self, places: &BTreeSet<Place>, rank: Rank) -> Option<Place> {
        let movable = |key: &Quoted| {
            self.by_quote.get(key).is_some_and(|suspect| {
                let progress = &suspect.progress;
                progress.taken_since.is_none() && progress.landed.is_none() && progress.challenges_before.is_none()
            })
        };
        places.iter().take_while(|(lower, _)| *lower < rank).find(|(_, key)| movable(key)).cloned()
    }

    /// Every suspect, by its quote's seq first.
    pub(crate) fn iter(&self) -> btree_map::Values<'_, Quoted, Suspect> {
        self.by_quote.values()
    }

    /// The suspect of the quote `key`.
    pub(super) fn get(&self, key: &Quoted) -> Option<&Suspect> {
        self.by_quote.get(key)
    }

    /// The suspect of the quote `key`, whose mid, record and history a change through it must leave as they are, since
    /// they rank it.
    pub(super) fn get_mut(&mut self, key: &Quoted) -> Option<&mut Suspect> {
        self.by_quote.get_mut(key)
    }

    /// Takes every suspect out, by its quote's seq first.
    pub(super) fn take(&mut self) -> Vec<Suspect> {
        self.per_source.clear();
        self.nearest.clear();
        std::mem::take(&mut self.by_quote).into_values().collect()
    }

    /// Puts `suspects`, taken out, back, each placed again by its record, which its step may have moved.
    pub(super) fn restore(&mut self, suspects: impl IntoIterator<Item = Suspect>) {
        for suspect in suspects {
            let key = quoted(&suspect);
            self.remove(&key);
            self.insert(key, rank(&suspect), suspect);
        }
    }

    /// Withdraws every suspect's refusal, which does not rank it; whether one was refused.
    pub(super) fn withdraw_refusals(&mut self) -> bool {
        let mut withdrawn = false;
        for suspect in self.by_quote.values_mut() {
            withdrawn |= std::mem::replace(&mut suspect.progress.refused, false);
        }
        withdrawn
    }

    /// Every suspect, as the kept file holds them.
    pub(super) fn listed(&self) -> Vec<Suspect> {
        self.by_quote.values().cloned().collect()
    }

    /// Whether the quote `key` is kept.
    pub(super) fn contains(&self, key: &Quoted) -> bool {
        self.by_quote.contains_key(key)
    }

    /// Keeps `suspect`, of the quote `key`, at `rank`.
    fn insert(&mut self, key: Quoted, rank: Rank, suspect: Suspect) {
        let source = (suspect.market, suspect.source.clone());
        self.per_source.entry(source).or_default().insert((rank, key.clone()));
        self.nearest.insert((rank, key.clone()));
        self.by_quote.insert(key, suspect);
    }

    /// Lets go of the suspect of the quote `key`, if kept.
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

/// `suspect`'s rank.
fn rank(suspect: &Suspect) -> Rank {
    (suspect.progress.history.is_some(), outside(suspect))
}

/// `suspect`'s quote, as the suspects are keyed.
pub(super) fn quoted(suspect: &Suspect) -> Quoted {
    let named = suspect.named();
    (named.seq, named.market, named.source, named.mid, named.ts, suspect.contract.clone())
}
