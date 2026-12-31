//! The quote check's alerts. Each is derived at every poll from what the check holds and raised at every poll while it
//! stands, as the watcher's other alerts are, so a restart or an alert lost on its way out raises it again; and each is
//! resolved at the first poll that no longer finds it. At the first poll after a start, each alert of a market and
//! source the record declares that does not stand is resolved, and the rule set's warning is resolved at the first good
//! read, so a resolution an earlier run logged that never reached the router is logged again; the router pages a
//! resolution only for an episode it holds open. Critical `watch_quote_false` is raised for each market and
//! source while one of its quotes is false, both checks finding it outside, and no challenge has taken it. Warning
//! `watch_quote_challenge_refused` is raised for each market and source while the chain would refuse the watcher's
//! challenge of one of its false quotes. Warning `watch_quote_rules_unread` is raised while the price vote's rule set
//! has not read for `RULES_UNREAD_POLLS` polls in a row. Warning `watch_quote_challenger_held` is raised for the
//! challenger's account while a transaction it signed has held back every new challenge for `LANDING_FOR`, its nonce
//! not yet passed by the chain (`checker::held`). Warning `watch_quotes_dropped` is raised for each market and
//! source at every poll that lets quotes of it outside the record go unchecked past the suspects' caps. Warning
//! `watch_source_unchecked`, for each market and source the log names that the watcher does not record, is the sweep's
//! of the sources not recorded (`unchecked`).

use std::collections::{BTreeMap, BTreeSet};

use alloy::primitives::{Address, U256};
use engine_core::types::MarketId;
use tracing::{error, info, warn};

use crate::watch::quotes::check::{Progress, Suspect};
use crate::watch::quotes::checker::{MAX_PER_SOURCE, MAX_SUSPECTS, Suspects};

/// The polls in a row the price vote's rule set may go unread before the watcher warns.
pub(crate) const RULES_UNREAD_POLLS: u32 = 3;

/// A market and a source, which key the quote alerts.
pub(crate) type Key = (MarketId, String);

/// The suspects of one key an alert stands for: the earliest and latest seq, how many, and the latest.
struct Span<'a> {
    first: u64,
    count: usize,
    latest: &'a Suspect,
}

/// Why the watcher's challenge of a false quote was refused, for its warning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The estimate shows the chain would refuse it: the challenger's USDC and the bond, in USDC base units.
    Funds { balance: U256, bond: U256 },
    /// Every provider refused its broadcast, or its bond's approval's, for the reasons given.
    Broadcast(String),
}

/// The alerts the check holds open, and what it says in them.
#[derive(Default)]
pub(crate) struct Alerts {
    /// Whether the first poll took the alerts that may stand from an earlier run.
    started: bool,
    /// Whether a read of the rule set has succeeded since the start.
    rules_read: bool,
    /// The keys `watch_quote_false`, `watch_quote_challenge_refused` and `watch_quotes_dropped` stood for at the last
    /// poll.
    paged: BTreeSet<Key>,
    refused: BTreeSet<Key>,
    dropped: BTreeSet<Key>,
    /// What each key's last refusal this run said.
    refusals: BTreeMap<Key, Refusal>,
    /// Whether `watch_quote_challenger_held` stood at the last poll that read the challenger's nonce, taken to at a
    /// start, so the first such poll that finds no hold resolves an episode an earlier run left open.
    held: bool,
    /// The polls in a row the rule set has not read.
    rules_unread: u32,
}

impl Alerts {
    /// Takes, at the first poll alone, every alert that may stand from an earlier run: those the kept suspects stand
    /// for, one of each kind for every market and source of `declared`, those the record declares, and the
    /// challenger's hold, so the poll resolves each it does not find.
    pub(crate) fn start(&mut self, suspects: &Suspects, declared: BTreeSet<Key>) {
        if !std::mem::replace(&mut self.started, true) {
            let kept =
                |holds: fn(&Progress) -> bool| spans(suspects, holds).into_keys().chain(declared.iter().cloned());
            self.paged = kept(|progress| progress.paged).collect();
            self.refused = kept(|progress| progress.refused).collect();
            self.dropped = declared;
            self.held = true;
        }
    }

    /// Raises `watch_quotes_dropped` for each market and source of `dropped`, with how many quotes of it outside the
    /// record the poll let go unchecked past the suspects' caps, and resolves each the last poll raised that it does
    /// not name.
    pub(crate) fn dropped(&mut self, dropped: BTreeMap<Key, usize>) {
        for ((market, source), count) in &dropped {
            warn!(
                alert = "watch_quotes_dropped",
                market,
                source,
                "{count} quotes from {source} for market {market} that lie outside the watcher's record were let go \
                 unchecked, past the most suspects kept, {MAX_PER_SOURCE} of a market and source and {MAX_SUSPECTS} in \
                 all: a false quote among them is neither paged nor challenged"
            );
        }
        let dropped: BTreeSet<Key> = dropped.into_keys().collect();
        for (market, source) in self.dropped.difference(&dropped) {
            info!(
                alert_resolved = "watch_quotes_dropped",
                market,
                source,
                "no quote from {source} for market {market} that lies outside the watcher's record is let go past the \
                 most suspects kept"
            );
        }
        self.dropped = dropped;
    }

    /// Marks `suspect` refused: the chain or the providers refuse the watcher's challenge of it, as `refusal` says.
    pub(crate) fn refused(&mut self, suspect: &mut Suspect, refusal: Refusal) {
        suspect.progress.refused = true;
        self.refusals.insert((suspect.market, suspect.source.clone()), refusal);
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

    /// Raises `watch_quote_challenger_held` for `account` while `held` names the nonce of a transaction it signed that
    /// has held back every new challenge, and for how long in seconds; resolves it once a poll finds none held so long.
    pub(crate) fn challenger_held(&mut self, account: Address, held: Option<(u64, u64)>) {
        match held {
            Some((nonce, seconds)) => {
                self.held = true;
                warn!(
                    alert = "watch_quote_challenger_held",
                    %account,
                    "the challenger's transaction at nonce {nonce} has held back every new challenge for {seconds} s: \
                     the chain has not passed its nonce, and no challenge goes out until it does"
                );
            }
            None if std::mem::take(&mut self.held) => info!(
                alert_resolved = "watch_quote_challenger_held",
                %account,
                "no transaction the challenger signed holds back its challenges"
            ),
            None => {}
        }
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
///
/// The line's `rules` field is the version of the rule set that judged the quote. A challenge of the quote must name
/// that version, so the line is logged again whenever another rule set judges the quote false.
pub(crate) fn page(suspect: &mut Suspect) {
    let (lo, hi) = suspect.progress.history.clone().unwrap_or_default();
    info!(
        seq = suspect.seq,
        market = suspect.market,
        source = suspect.source,
        rules = suspect.rules_version,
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
         more than {} bps under rule set {}",
        latest.mid,
        latest.ts,
        contract(latest),
        latest.record.0,
        latest.record.1,
        latest.tolerance_bps,
        latest.rules_version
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

/// The warning that the chain or the providers refuse the watcher's challenges of the quotes `span` stands for from
/// `source` for `market`, with what the last refusal said, `refusal`, once one is known.
fn refused_text((market, source): (MarketId, &str), span: &Span<'_>, refusal: Option<&Refusal>) -> String {
    let (quotes, taken) = if span.count == 1 {
        let quotes =
            format!("challenge of the false quote from {source} for market {market} at seq {}", span.latest.seq);
        (quotes, "the quote is")
    } else {
        let (count, first, last) = (span.count, span.first, span.latest.seq);
        (
            format!("challenges of {count} false quotes from {source} for market {market}, from seq {first} to {last}"),
            "the quotes are",
        )
    };
    match refusal {
        Some(Refusal::Broadcast(why)) => format!("the providers refuse the broadcast of the watcher's {quotes}: {why}"),
        Some(Refusal::Funds { balance, bond }) => format!(
            "the chain refuses the watcher's {quotes}: the challenger holds {balance} USDC base units for a bond of \
             {bond}, or {taken} challenged or decided already"
        ),
        None => format!("the chain refuses the watcher's {quotes}, or {taken} challenged or decided already"),
    }
}

/// The contract `suspect`'s quote is of, as the alerts name it.
fn contract(suspect: &Suspect) -> String {
    suspect.contract.as_ref().map(|code| format!(" for contract {code}")).unwrap_or_default()
}
