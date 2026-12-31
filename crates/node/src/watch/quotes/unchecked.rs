//! This module counts the quotes that the watcher cannot check, within limits, whatever markets and sources the log
//! names.
//!
//! The log may name any market and any source. This module holds the counts, the alert `watch_source_unchecked` and the
//! stored file within limits all the same.
//!
//! # Entries
//!
//! A source that the watcher does not record has an entry of its own, by market. At most `MAX_UNRECORDED` sources, 64,
//! have one. A source gets one only while a listing or the record names its market. An entry records when a logged
//! quote last named the source, and when its warning resolved. An entry is stored for a day after its warning
//! resolves, so the first sweep after a start logs the resolution again.
//!
//! Every other source is counted under `OTHER`, which has one entry and one episode of `watch_source_unchecked`.
//!
//! # The metric
//!
//! The metric `watch_quote_unchecked` labels each unchecked quote in one of three ways:
//!
//! - a quote of a source that the watcher records, by its market and source;
//! - a quote of a source with an entry of its own, by that entry;
//! - any other quote, as `OTHER`.
//!
//! A forgotten entry takes its label out of the metric, so the metric's labels also stay within the limit. The
//! exception is an entry whose market and source a recorded series shares. The quotes of that series go on counting
//! under the label.

use std::collections::BTreeMap;

use engine_core::types::{MarketId, Millis};
use tracing::{info, warn};

use crate::metrics::SourceLabel;
use crate::watch::quotes::state::{Unchecked, Unrecorded as KeptSource};

/// The most unrecorded sources that have an entry of their own, 64.
pub(crate) const MAX_UNRECORDED: usize = 64;
/// The market and source under which every other quote that the watcher cannot check is counted.
pub(crate) const OTHER: &str = "other";
/// How long an unrecorded source stays paged after its last unchecked quote, ten minutes.
pub(crate) const UNRECORDED_QUIET_MS: Millis = 600_000;
/// How long a source whose warning resolved is stored, a day, so that a start logs its resolution again.
const RESOLVED_FOR_MS: Millis = 86_400_000;

/// The warning's text for a source with an entry of its own.
const NAMED_TEXT: &str = "the log holds quotes from a source the watcher does not record, which it cannot check";
/// The warning's text for the quotes counted under `OTHER`.
const OTHER_TEXT: &str = "the log holds quotes the watcher cannot check from sources it does not record, past the most \
                          it names one by one or for markets no listing or record names";
/// The resolution's text for either warning.
const RESOLVED_TEXT: &str = "no unchecked quote from the source";

/// The unrecorded sources that logged quotes named, and the quotes counted under `OTHER`.
#[derive(Debug, Default)]
pub(crate) struct Unrecorded {
    named: BTreeMap<(MarketId, String), Unchecked>,
    other: Option<Unchecked>,
    /// Whether a sweep has run since the start.
    swept: bool,
}

/// What a sweep does with one entry.
enum Step {
    Warn,
    Resolve,
    Keep,
    Forget,
}

impl Unrecorded {
    /// Returns the entries that a stored file holds, `kept` and `other`. The entries past `MAX_UNRECORDED` are folded
    /// into `OTHER`.
    pub(crate) fn of(kept: &[KeptSource], other: Option<Unchecked>) -> Self {
        let mut unrecorded = Self { other, ..Self::default() };
        for source in kept {
            let unchecked = Unchecked { last_ms: source.last_ms, resolved_ms: source.resolved_ms };
            if unrecorded.named.len() < MAX_UNRECORDED {
                unrecorded.named.insert((source.market, source.source.clone()), unchecked);
            } else {
                unrecorded.fold(unchecked);
            }
        }
        unrecorded
    }

    /// Records a quote of `market` from `source`, which the watcher does not record, at `now`. `known` says whether a
    /// listing or the record names the market. The quote goes under the source's own entry when it has one, or when
    /// room is left and the market is known. Otherwise, it goes under `OTHER`. Returns the label that the quote is
    /// counted under.
    pub(crate) fn note(&mut self, (market, source): (MarketId, &str), known: bool, now: Millis) -> SourceLabel {
        let key = (market, source.to_owned());
        let standing = Unchecked { last_ms: now, resolved_ms: None };
        if self.named.contains_key(&key) || (known && self.named.len() < MAX_UNRECORDED) {
            self.named.insert(key, standing);
            return named(market, source);
        }
        self.other = Some(standing);
        other_label()
    }

    /// Returns the label of a quote of `market` from `source` that is counted as unchecked for another reason.
    /// `recorded` says whether the watcher records the quote's series.
    pub(crate) fn label(&self, (market, source): (MarketId, &str), recorded: bool) -> SourceLabel {
        if recorded || self.named.contains_key(&(market, source.to_owned())) {
            named(market, source)
        } else {
            other_label()
        }
    }

    /// Sweeps the entries at `now`:
    ///
    /// - It warns of each entry that a logged quote named in the last `UNRECORDED_QUIET_MS`.
    /// - It resolves each entry that has been quiet for longer.
    /// - At the first sweep after a start, it logs again the resolution of each entry already resolved.
    /// - It forgets each entry resolved more than a day before.
    ///
    /// Returns whether an entry changed, and the label of each forgotten entry, which the metric lets go. The
    /// exception is an entry whose market and source a recorded series shares, as `recorded` says. That series goes on
    /// counting under the same label, so its label is not returned.
    pub(crate) fn sweep(&mut self, now: Millis, recorded: impl Fn(MarketId, &str) -> bool) -> (bool, Vec<SourceLabel>) {
        let first = !std::mem::replace(&mut self.swept, true);
        let (mut changed, mut forgotten) = (false, Vec::new());
        self.named.retain(|(market, source), unchecked| match step(unchecked, now, first, &mut changed) {
            Step::Warn => {
                warn!(alert = "watch_source_unchecked", market, source, "{NAMED_TEXT}");
                true
            }
            Step::Resolve => {
                info!(alert_resolved = "watch_source_unchecked", market, source, "{RESOLVED_TEXT}");
                true
            }
            Step::Keep => true,
            Step::Forget => {
                if !recorded(*market, source) {
                    forgotten.push(named(*market, source));
                }
                false
            }
        });
        if let Some(mut other) = self.other.take() {
            let keep = match step(&mut other, now, first, &mut changed) {
                Step::Warn => {
                    warn!(alert = "watch_source_unchecked", market = OTHER, source = OTHER, "{OTHER_TEXT}");
                    true
                }
                Step::Resolve => {
                    info!(alert_resolved = "watch_source_unchecked", market = OTHER, source = OTHER, "{RESOLVED_TEXT}");
                    true
                }
                Step::Keep => true,
                Step::Forget => {
                    forgotten.push(other_label());
                    false
                }
            };
            if keep {
                self.other = Some(other);
            }
        }
        (changed, forgotten)
    }

    /// Returns the entries in the form that the stored file holds them, as the named entries and `OTHER`'s entry.
    pub(crate) fn kept(&self) -> (Vec<KeptSource>, Option<Unchecked>) {
        let named = self.named.iter().map(|((market, source), unchecked)| KeptSource {
            market: *market,
            source: source.clone(),
            last_ms: unchecked.last_ms,
            resolved_ms: unchecked.resolved_ms,
        });
        (named.collect(), self.other)
    }

    /// Folds `unchecked` into `OTHER`'s entry. The folded entry stands while either entry stands, and takes the later
    /// quote time of the two.
    fn fold(&mut self, unchecked: Unchecked) {
        self.other = Some(match self.other {
            None => unchecked,
            Some(other) => Unchecked {
                last_ms: other.last_ms.max(unchecked.last_ms),
                resolved_ms: other.resolved_ms.zip(unchecked.resolved_ms).map(|(one, two)| one.max(two)),
            },
        });
    }
}

/// Returns what a sweep at `now` does with the entry `unchecked`. `first` says whether the sweep is the first since the
/// start. Sets `changed` when the step changes the entry.
fn step(unchecked: &mut Unchecked, now: Millis, first: bool, changed: &mut bool) -> Step {
    match unchecked.resolved_ms {
        None if now.saturating_sub(unchecked.last_ms) > UNRECORDED_QUIET_MS => {
            unchecked.resolved_ms = Some(now);
            *changed = true;
            Step::Resolve
        }
        None => Step::Warn,
        Some(resolved) if now.saturating_sub(resolved) > RESOLVED_FOR_MS => {
            *changed = true;
            Step::Forget
        }
        Some(_) if first => Step::Resolve,
        Some(_) => Step::Keep,
    }
}

/// Returns the label of `market` and `source`.
fn named(market: MarketId, source: &str) -> SourceLabel {
    SourceLabel { market: market.to_string(), source: source.to_owned() }
}

/// Returns the label under which every other quote is counted.
fn other_label() -> SourceLabel {
    SourceLabel { market: OTHER.to_owned(), source: OTHER.to_owned() }
}
