//! The quote check's alerts. Each is derived at every poll from what the check holds and raised at every poll while it
//! stands, as the watcher's other alerts are, so a restart or an alert lost on its way out raises it again; and each is
//! resolved at the first poll that no longer finds it. At the first poll after a start, each alert of a market and
//! source the record declares that does not stand is resolved, and the rule set's warning is resolved at the first good
//! read, so a resolution an earlier run logged that never reached the router is logged again; the router pages a
//! resolution only for an episode it holds open. Critical `watch_quote_false` is raised for each market and
//! source while one of its quotes is false, both checks finding it outside, and no challenge has taken it. Warning
//! `watch_quote_challenge_refused` is raised for each market and source while the chain would refuse the watcher's
//! challenge of one of its false quotes. Warning `watch_quote_rules_unread` is raised while the price vote's rule set
//! has not read for `RULES_UNREAD_POLLS` polls in a row. Warning `watch_source_unchecked` is raised for each market and
//! source the log names that the watcher does not record; once resolved, the source is kept for a day, and the first
//! poll after a start logs its resolution again.

use std::collections::{BTreeMap, BTreeSet};

use alloy::primitives::{Address, U256};
use engine_core::types::{MarketId, Millis};
use tracing::{error, info, warn};

use crate::watch::quotes::check::{Progress, Suspect};
use crate::watch::quotes::checker::Suspects;

/// How long a source the watcher does not record stays paged after its last unchecked quote.
pub(crate) const UNRECORDED_QUIET_MS: Millis = 600_000;
/// How long a source whose warning resolved is kept, so a start logs its resolution again.
const RESOLVED_FOR_MS: Millis = 86_400_000;
/// The polls in a row the price vote's rule set may go unread before the watcher warns.
pub(crate) const RULES_UNREAD_POLLS: u32 = 3;

/// A market and a source, which key the false quotes' alerts.
type Key = (MarketId, String);

/// The suspects of one key an alert stands for: the earliest and latest seq, how many, and the latest.
struct Span<'a> {
    first: u64,
    count: usize,
    latest: &'a Suspect,
}

/// A source the watcher does not record that a logged quote named: when one last did, by the watcher's clock, and
/// when its warning resolved, none while it stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Unchecked {
    pub last_ms: Millis,
    pub resolved_ms: Option<Millis>,
}

/// The alerts the check holds open, and what it says in them.
#[derive(Default)]
pub(crate) struct Alerts {
    /// Whether the first poll took the alerts that may stand from an earlier run.
    started: bool,
    /// Whether a poll has taken the sources not recorded since the start.
    unrecorded_taken: bool,
    /// Whether a read of the rule set has succeeded since the start.
    rules_read: bool,
    /// The keys `watch_quote_false` and `watch_quote_challenge_refused` stood for at the last poll.
    paged: BTreeSet<Key>,
    refused: BTreeSet<Key>,
    /// The challenger's USDC and the bond at each key's last refusal this run, in USDC base units.
    refusals: BTreeMap<Key, (U256, U256)>,
    /// The polls in a row the rule set has not read.
    rules_unread: u32,
}

impl Alerts {
    /// Takes, at the first poll alone, every alert that may stand from an earlier run: those the kept suspects stand
    /// for, and one of each kind for every market and source of `declared`, those the record declares, so the poll
    /// resolves each it does not find.
    pub(crate) fn start(&mut self, suspects: &Suspects, declared: BTreeSet<Key>) {
        if !std::mem::replace(&mut self.started, true) {
            let kept =
                |holds: fn(&Progress) -> bool| spans(suspects, holds).into_keys().chain(declared.iter().cloned());
            self.paged = kept(|progress| progress.paged).collect();
            self.refused = kept(|progress| progress.refused).collect();
        }
    }

    /// Marks `suspect` refused: the chain would refuse the watcher's challenge of it, its challenger holding `balance`
    /// USDC base units for a bond of `bond`.
    pub(crate) fn refused(&mut self, suspect: &mut Suspect, balance: U256, bond: U256) {
        suspect.progress.refused = true;
        self.refusals.insert((suspect.market, suspect.source.clone()), (balance, bond));
    }

    /// Raises each alert `suspects` stand for, and resolves each the last poll raised that they no longer do.
    pub(crate) fn assert(&mut self, suspects: &Suspects) {
        let paged = spans(suspects, |progress| progress.paged);
        for ((market, source), span) in &paged {
            error!(alert = "watch_quote_false", market, source, "{}", false_text((*market, source), span));
        }
        let refused = spans(suspects, |progress| progress.refused);
        for (key, span) in &refused {
            let (market, source) = key;
            let text = refused_text((*market, source), span, self.refusals.get(key));
            warn!(alert = "watch_quote_challenge_refused", market, source, "{text}");
        }
        let (paged, refused): (BTreeSet<Key>, BTreeSet<Key>) =
            (paged.into_keys().collect(), refused.into_keys().collect());
        for (market, source) in self.paged.difference(&paged) {
            info!(
                alert_resolved = "watch_quote_false",
                market,
                source,
                "no quote from {source} for market {market} is false and unchallenged: each is challenged, past its \
                 checkpoint's window or let go"
            );
        }
        for (market, source) in self.refused.difference(&refused) {
            info!(
                alert_resolved = "watch_quote_challenge_refused",
                market, source, "the chain refuses no waiting challenge of a quote from {source} for market {market}"
            );
        }
        self.refusals.retain(|key, _| refused.contains(key));
        (self.paged, self.refused) = (paged, refused);
    }

    /// Notes a poll whose read of the current rule set of `vote` failed with `error`, and warns once
    /// `RULES_UNREAD_POLLS` such polls have run in a row.
    pub(crate) fn rules_unread(&mut self, vote: Address, error: &anyhow::Error) {
        self.rules_unread = self.rules_unread.saturating_add(1);
        if self.rules_unread < RULES_UNREAD_POLLS {
            warn!(contract = %vote, "the price vote's current rule set cannot be read: {error:#}");
            return;
        }
        warn!(
            alert = "watch_quote_rules_unread",
            contract = %vote,
            "the price vote's current rule set has not read for {} polls in a row, so no quote is checked or \
             challenged until it does: {error:#}",
            self.rules_unread
        );
    }

    /// Notes a poll that read the current rule set of `vote`, which resolves the warning a run of failed reads raised,
    /// and at the first such read since the start whatever raised it.
    pub(crate) fn rules_read(&mut self, vote: Address) {
        let first = !std::mem::replace(&mut self.rules_read, true);
        if std::mem::take(&mut self.rules_unread) >= RULES_UNREAD_POLLS || first {
            info!(alert_resolved = "watch_quote_rules_unread", contract = %vote, "the price vote's current rule set reads");
        }
    }
}

/// Marks `suspect` false: both its source's record and its published history put it outside its tolerance. Its market
/// and source's `watch_quote_false` stands for it from then on.
pub(crate) fn page(suspect: &mut Suspect) {
    let (lo, hi) = suspect.progress.history.clone().unwrap_or_default();
    info!(
        seq = suspect.seq,
        market = suspect.market,
        source = suspect.source,
        "the logged quote is false: {} from {} at {}{} lies outside both the watcher's record, {} to {}, and the \
         source's published history, {lo} to {hi}, by more than {} bps",
        suspect.mid,
        suspect.source,
        suspect.ts,
        contract(suspect),
        suspect.record.0,
        suspect.record.1,
        suspect.tolerance_bps
    );
    suspect.progress.paged = true;
}

impl Alerts {
    /// Warns of each source of `sources` the watcher does not record that a logged quote named in the last
    /// `UNRECORDED_QUIET_MS` by `now`, and resolves those quiet longer; logs again, the first time after a start, the
    /// resolution of each resolved since; and forgets those resolved a day before. Gives whether `sources` changed.
    pub(crate) fn unrecorded(&mut self, sources: &mut BTreeMap<Key, Unchecked>, now: Millis) -> bool {
        let first = !std::mem::replace(&mut self.unrecorded_taken, true);
        let mut changed = false;
        sources.retain(|(market, source), unchecked| match unchecked.resolved_ms {
            None if now.saturating_sub(unchecked.last_ms) > UNRECORDED_QUIET_MS => {
                info!(alert_resolved = "watch_source_unchecked", market, source, "no unchecked quote from the source");
                unchecked.resolved_ms = Some(now);
                changed = true;
                true
            }
            None => {
                warn!(
                    alert = "watch_source_unchecked",
                    market,
                    source,
                    "the log holds quotes from a source the watcher does not record, which it cannot check"
                );
                true
            }
            Some(resolved) if now.saturating_sub(resolved) > RESOLVED_FOR_MS => {
                changed = true;
                false
            }
            Some(_) => {
                if first {
                    info!(
                        alert_resolved = "watch_source_unchecked",
                        market, source, "no unchecked quote from the source"
                    );
                }
                true
            }
        });
        changed
    }
}

/// The suspects whose progress `holds`, by market and source.
fn spans(suspects: &Suspects, holds: impl Fn(&Progress) -> bool) -> BTreeMap<Key, Span<'_>> {
    let mut spans: BTreeMap<Key, Span<'_>> = BTreeMap::new();
    for suspect in suspects.iter().filter(|suspect| holds(&suspect.progress)) {
        let key = (suspect.market, suspect.source.clone());
        let span = spans.entry(key).or_insert(Span { first: suspect.seq, count: 0, latest: suspect });
        span.count += 1;
        span.first = span.first.min(suspect.seq);
        if suspect.seq > span.latest.seq {
            span.latest = suspect;
        }
    }
    spans
}

/// The page of the false quotes `span` stands for from `source` for `market`.
fn false_text((market, source): (MarketId, &str), span: &Span<'_>) -> String {
    let latest = span.latest;
    let (lo, hi) = latest.progress.history.clone().unwrap_or_default();
    let quote = format!(
        "{} at {}{}, against the watcher's record of {} to {} and the source's published history of {lo} to {hi}, by \
         more than {} bps",
        latest.mid,
        latest.ts,
        contract(latest),
        latest.record.0,
        latest.record.1,
        latest.tolerance_bps
    );
    if span.count == 1 {
        return format!(
            "the log holds a quote from {source} for market {market}, at seq {}, that lies outside both the watcher's \
             record and the source's published history: {quote}",
            latest.seq
        );
    }
    format!(
        "the log holds {} quotes from {source} for market {market}, from seq {} to {}, that lie outside both the \
         watcher's record and the source's published history; the latest, at seq {}, is {quote}",
        span.count, span.first, latest.seq, latest.seq
    )
}

/// The warning that the chain refuses the watcher's challenges of the quotes `span` stands for from `source` for
/// `market`, with the challenger's USDC and the bond at the last refusal, `funds`, once one is known.
fn refused_text((market, source): (MarketId, &str), span: &Span<'_>, funds: Option<&(U256, U256)>) -> String {
    let funds = funds
        .map(|(balance, bond)| format!(": the challenger holds {balance} USDC base units for a bond of {bond}"))
        .unwrap_or_default();
    if span.count == 1 {
        return format!(
            "the chain refuses the watcher's challenge of the false quote from {source} for market {market} at seq \
             {}{funds}, or the quote is challenged or decided already",
            span.latest.seq
        );
    }
    format!(
        "the chain refuses the watcher's challenges of {} false quotes from {source} for market {market}, from seq {} \
         to {}{funds}, or the quotes are challenged or decided already",
        span.count, span.first, span.latest.seq
    )
}

/// The contract `suspect`'s quote is of, as the alerts name it.
fn contract(suspect: &Suspect) -> String {
    suspect.contract.as_ref().map(|code| format!(" for contract {code}")).unwrap_or_default()
}
