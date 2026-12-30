//! The quotes the watcher cannot check, counted within bounds whatever markets and sources the log names. A source the
//! watcher does not record keeps an entry of its own, by market, for at most `MAX_UNRECORDED` of them and only while a
//! listing or the record names the market: when a logged quote last named it, and when its warning resolved, kept a
//! day after that so the first sweep after a start logs the resolution again. Every other is counted under `OTHER`,
//! one entry and one episode of `watch_source_unchecked`. The metric `watch_quote_unchecked` names a quote of a source
//! the watcher records by its market and source, one of a source with an entry of its own by that entry, and any other
//! as `OTHER`; an entry forgotten takes its label out of the metric, so its labels stay within the bound too, unless a
//! series the watcher records has its market and source, whose quotes count on under it.

use std::collections::BTreeMap;

use engine_core::types::{MarketId, Millis};
use tracing::{info, warn};

use crate::metrics::SourceLabel;
use crate::watch::quotes::state::{Unchecked, Unrecorded as KeptSource};

/// The most sources the watcher does not record that keep an entry of their own.
pub(crate) const MAX_UNRECORDED: usize = 64;
/// The market and source every other quote the watcher cannot check is counted under.
pub(crate) const OTHER: &str = "other";
/// How long a source the watcher does not record stays paged after its last unchecked quote.
pub(crate) const UNRECORDED_QUIET_MS: Millis = 600_000;
/// How long a source whose warning resolved is kept, so a start logs its resolution again.
const RESOLVED_FOR_MS: Millis = 86_400_000;

/// The warning of a source with an entry of its own.
const NAMED_TEXT: &str = "the log holds quotes from a source the watcher does not record, which it cannot check";
/// The warning of the quotes counted under `OTHER`.
const OTHER_TEXT: &str = "the log holds quotes the watcher cannot check from sources it does not record, past the most \
                          it names one by one or for markets no listing or record names";
/// The resolution of either.
const RESOLVED_TEXT: &str = "no unchecked quote from the source";

/// The sources the watcher does not record that logged quotes named, and the quotes counted under `OTHER`.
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
    /// The entries a kept file holds, `kept` and `other`: those past `MAX_UNRECORDED` folded into `OTHER`.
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

    /// Notes a quote of `market` from `source`, which the watcher does not record, at `now`, `known` whether a listing
    /// or the record names the market: under its own entry where it has one, or room is left and the market is known,
    /// else under `OTHER`. Gives the label it is counted under.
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

    /// The label of a quote of `market` from `source` counted unchecked for another reason, `recorded` whether the
    /// watcher records its series.
    pub(crate) fn label(&self, (market, source): (MarketId, &str), recorded: bool) -> SourceLabel {
        if recorded || self.named.contains_key(&(market, source.to_owned())) {
            named(market, source)
        } else {
            other_label()
        }
    }

    /// Warns of each entry a logged quote named in the last `UNRECORDED_QUIET_MS` by `now`, and resolves those quiet
    /// longer; logs again, at the first sweep after a start, the resolution of each resolved since; and forgets those
    /// resolved a day before. Gives whether an entry changed, and the label of each forgotten, which the metric lets
    /// go, but for one whose market and source a series the watcher records shares, as `recorded` says, which counts on
    /// under the same label.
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

    /// The entries as the kept file holds them: those of their own, and `OTHER`'s.
    pub(crate) fn kept(&self) -> (Vec<KeptSource>, Option<Unchecked>) {
        let named = self.named.iter().map(|((market, source), unchecked)| KeptSource {
            market: *market,
            source: source.clone(),
            last_ms: unchecked.last_ms,
            resolved_ms: unchecked.resolved_ms,
        });
        (named.collect(), self.other)
    }

    /// Folds `unchecked` into `OTHER`'s entry: standing while either stands, from the later quote of the two.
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

/// What a sweep at `now` does with the entry `unchecked`, `first` whether it is the first since the start, noting in
/// `changed` an entry it changes.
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

/// The label of `market` and `source`.
fn named(market: MarketId, source: &str) -> SourceLabel {
    SourceLabel { market: market.to_string(), source: source.to_owned() }
}

/// The label every other quote is counted under.
fn other_label() -> SourceLabel {
    SourceLabel { market: OTHER.to_owned(), source: OTHER.to_owned() }
}
