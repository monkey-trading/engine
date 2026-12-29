//! The quote check's alerts, each keyed by the quote it concerns (its seq, market and source) or by the market and
//! source it cannot check, and each resolved by what ends it: Critical `watch_quote_false` for a quote both checks find
//! outside, until it is challenged or can no longer be; Warning `watch_quote_challenge_refused` while the chain would
//! refuse the watcher's challenge of it; and Warning `watch_source_unchecked` while the log names a source the watcher
//! does not record.

use std::collections::BTreeMap;

use alloy::primitives::U256;
use engine_core::types::{MarketId, Millis};
use tracing::{error, info, warn};

use crate::watch::quotes::check::Suspect;

/// How long a source the watcher does not record stays paged after its last unchecked quote.
pub(crate) const UNRECORDED_QUIET_MS: Millis = 600_000;

/// Pages `suspect` as false: both its source's record and its published history put it outside its tolerance.
pub(crate) fn page(suspect: &mut Suspect) {
    let (lo, hi) = suspect.progress.history.clone().unwrap_or_default();
    let contract = suspect.contract.as_ref().map(|code| format!(" for contract {code}")).unwrap_or_default();
    error!(
        alert = "watch_quote_false",
        seq = suspect.seq,
        market = suspect.market,
        source = suspect.source,
        "the log holds a quote of {} from {} at {}{contract} that lies outside both the watcher's record, {} to {}, \
         and the source's published history, {lo} to {hi}, by more than {} bps",
        suspect.mid,
        suspect.source,
        suspect.ts,
        suspect.record.0,
        suspect.record.1,
        suspect.tolerance_bps
    );
    suspect.progress.paged = true;
}

/// Warns that the chain would refuse the watcher's challenge of `suspect`, its challenger holding `balance` USDC base
/// units for a bond of `bond`.
pub(crate) fn refused(suspect: &mut Suspect, balance: U256, bond: U256) {
    warn!(
        alert = "watch_quote_challenge_refused",
        seq = suspect.seq,
        market = suspect.market,
        source = suspect.source,
        "the chain refuses the watcher's challenge of a false quote: the challenger holds {balance} USDC base units for \
         a bond of {bond}, or the quote is challenged or decided already"
    );
    suspect.progress.refused = true;
}

/// Ends the refusal raised for `suspect`, if one is: `how` says why.
pub(crate) fn end_refusal(suspect: &mut Suspect, how: &str) {
    if std::mem::take(&mut suspect.progress.refused) {
        info!(
            alert_resolved = "watch_quote_challenge_refused",
            seq = suspect.seq,
            market = suspect.market,
            source = suspect.source,
            "{how}"
        );
    }
}

/// Ends the page and the refusal raised for `suspect`, those that are: `how` says why.
pub(crate) fn end(suspect: &mut Suspect, how: &str) {
    if std::mem::take(&mut suspect.progress.paged) {
        info!(
            alert_resolved = "watch_quote_false",
            seq = suspect.seq,
            market = suspect.market,
            source = suspect.source,
            "{how}"
        );
    }
    end_refusal(suspect, how);
}

/// Warns of each source the watcher does not record that a logged quote named in the last `UNRECORDED_QUIET_MS` by
/// `now`, and resolves and forgets those quiet longer.
pub(crate) fn unrecorded(sources: &mut BTreeMap<(MarketId, String), Millis>, now: Millis) {
    sources.retain(|(market, source), last| {
        if now.saturating_sub(*last) > UNRECORDED_QUIET_MS {
            info!(alert_resolved = "watch_source_unchecked", market, source, "no unchecked quote from the source");
            return false;
        }
        warn!(
            alert = "watch_source_unchecked",
            market, source, "the log holds quotes from a source the watcher does not record, which it cannot check"
        );
        true
    });
}
