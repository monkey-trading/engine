//! How the voter answers a challenge. What it reads, every honest voter reads the same, so they answer alike. The
//! command at the quote's seq must be a `Prices` command for the challenged market holding a quote of the challenged
//! source and contract at the challenged mid, spelt as the log spells it, and time, or the answer is inside: the
//! challenge names a quote the log does not hold. The voter reads the venue's history only once the reference window is
//! complete, `PUBLICATION_MARGIN_MS` past its end by the agreed block's time, so a trade, quote, candle or bar published
//! later cannot change an answer it committed. The market's asset class from the listings at or before the seq picks
//! the tolerance from the rule set the challenge recorded; the release's node config maps the source to its venue's
//! product, whose published trades or quote mids within the rule's window, else its candles or bars overlapping it, give
//! the reference range. The quote is outside when it lies more than the tolerance outside that range, judged in exact
//! decimals, and inside otherwise. What no voter can judge, an unknown class, a source that names no venue voters read,
//! no reference data, or, once the commit window is within a tenth of its end, a command the checked copy lacks or a
//! reference window not yet complete, is inconclusive. What only this voter cannot read gives no answer: at once, a
//! venue voters read whose product its node config lacks, as an older release's may, or whose `[vote.sources]` section
//! it lacks; and once the commit window is within a tenth of its end, a copy the watcher has not checked, listings its
//! own scan has not read through the command, or a venue that has not answered. The voter then abstains and commits
//! nothing, as other voters may read it.

use anyhow::Context;
use engine_core::Fixed;
use engine_core::command::{Command, Sequenced};
use engine_core::types::{AssetClass, Millis};
use serde::{Deserialize, Serialize};

use crate::config::VenuesSection;
use crate::vote::chain::{Answer, Quote, Rules};
use crate::vote::copy::{Catalog, Held};
use crate::vote::sources::{MINUTE_MS, Reference, Sources, Window, product_of};

/// Basis points in a whole.
const BPS: i128 = 10_000;
/// How long past the end of a quote's reference window the voter waits, by the agreed block's time, before it reads the
/// window's history: five minutes. The venues' REST histories (Coinbase's and Kraken's trades and candles, Massive's and
/// Alpaca's quotes and bars) cover a moment within seconds in normal running, and a minute's candle or bar is final once
/// its minute ends, so a window read this long after its end holds every trade and quote its venue will publish for it
/// and only closed candles and bars, and every honest voter reads the same history. Waiting costs nothing: the commit
/// window is hours long, and a challenge comes after the quote's time.
pub(crate) const PUBLICATION_MARGIN_MS: Millis = 5 * MINUTE_MS;
// Every candle or bar that overlaps a window starts by its end, so it has closed once the margin has passed.
const _: () = assert!(PUBLICATION_MARGIN_MS > MINUTE_MS);

/// The quote a challenge names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Named {
    pub seq: u64,
    pub market: u32,
    pub source: String,
    pub mid: String,
    pub ts: u64,
    /// The futures contract, empty for none.
    pub contract: String,
}

/// A decision and what it rests on, as the voter logs, keeps and shows it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    pub challenge: u64,
    pub quote: Named,
    pub class: Option<AssetClass>,
    pub rules_version: u64,
    pub window_secs: u32,
    pub tolerance_bps: Option<u16>,
    pub reference: Option<Reference>,
    /// How far outside the reference range the mid lies, in whole basis points of the nearer end, zero inside it.
    pub outside_bps: Option<i64>,
    pub answer: Answer,
    pub reason: String,
    /// The voter cannot read the quote's venue, which other voters may: it commits nothing.
    #[serde(default)]
    pub abstained: bool,
}

/// What a decision reads besides the challenge.
pub(crate) struct Inputs<'a> {
    pub catalog: &'a Catalog,
    pub venues: &'a VenuesSection,
    pub sources: &'a Sources,
}

impl Named {
    /// The quote `quote` names.
    pub(crate) fn of(quote: &Quote) -> Self {
        Self {
            seq: quote.seq,
            market: quote.market,
            source: quote.source.clone(),
            mid: quote.mid.clone(),
            ts: quote.ts,
            contract: quote.contractCode.clone(),
        }
    }
}

/// The answer to challenge `id` of `named`, judged by rule set `rules` of version `version`, given what the checked
/// copy holds at the quote's seq, `held`, at `now`, the agreed block's time in milliseconds. None while the copy is not
/// checked or lacks the command, the catalog has not reached it in the same copy, the reference window is not complete
/// (`PUBLICATION_MARGIN_MS`) or a source does not answer, unless `near_end`, when the answer is inconclusive for a
/// command the checked copy lacks or a window not complete, and otherwise the voter abstains.
/// Error cases:
/// - a source does not answer and the commit window is not near its end
pub(crate) async fn decide(
    inputs: &Inputs<'_>,
    id: u64,
    named: &Named,
    (version, rules): (u64, &Rules),
    held: &Held,
    (now, near_end): (Millis, bool),
) -> anyhow::Result<Option<Decision>> {
    let decision = Decision {
        challenge: id,
        quote: named.clone(),
        class: None,
        rules_version: version,
        window_secs: rules.window,
        tolerance_bps: None,
        reference: None,
        outside_bps: None,
        answer: Answer::Inconclusive,
        reason: String::new(),
        abstained: false,
    };
    let (command, generation) = match held {
        Held::Unchecked => {
            let reason = "the watcher has not checked its copy of the log".to_owned();
            return Ok(near_end.then_some(Decision { reason, abstained: true, ..decision }));
        }
        Held::Lacks(_) => {
            let reason = format!("the copy of the log does not hold command {}", named.seq);
            return Ok(near_end.then_some(Decision { reason, ..decision }));
        }
        Held::Command(command, generation) => (command, *generation),
    };
    let Some(mid) = self::held(command, named) else {
        let reason = format!("command {} holds no such quote", named.seq);
        return Ok(Some(Decision { answer: Answer::Inside, reason, ..decision }));
    };
    let read = inputs.catalog.generation() == Some(generation);
    if !read || inputs.catalog.through().is_none_or(|through| through < named.seq) {
        let reason = format!("the voter's own scan of the listings has not read through command {}", named.seq);
        return Ok(near_end.then_some(Decision { reason, abstained: true, ..decision }));
    }
    let Some(class) = inputs.catalog.class_at(named.market, named.seq) else {
        let reason = format!("no listing before command {} names market {}'s class", named.seq, named.market);
        return Ok(Some(Decision { reason, ..decision }));
    };
    let tolerance = rules.toleranceBps[class as usize];
    let decision = Decision { class: Some(class), tolerance_bps: Some(tolerance), ..decision };
    let contract = (!named.contract.is_empty()).then_some(named.contract.as_str());
    let Some(product) = product_of(inputs.venues, &named.source, named.market, contract) else {
        // A venue voters read whose product this voter's node config lacks, as an older release's does, is this
        // voter's gap alone; a source no voter reads is every voter's.
        if Sources::names_read_venue(&named.source) {
            let reason = "the node config lacks the quote's product".to_owned();
            return Ok(Some(Decision { reason, abstained: true, ..decision }));
        }
        let reason = format!("no voter reads the published history of {}", named.source);
        return Ok(Some(Decision { reason, ..decision }));
    };
    let Some(section) = Sources::section(product.venue) else {
        let reason = format!("no voter reads the published history of {}", named.source);
        return Ok(Some(Decision { reason, ..decision }));
    };
    if !inputs.sources.reads(product.venue) {
        let reason = format!("the voter has no [vote.sources.{section}] section to read {}'s history", named.source);
        return Ok(Some(Decision { reason, abstained: true, ..decision }));
    }
    let window = window_of(named.ts, rules.window)?;
    let complete = window.to.saturating_add(PUBLICATION_MARGIN_MS);
    if now < complete {
        let reason = format!("the reference window ends at {} and is complete from {complete}", window.to);
        return Ok(near_end.then_some(Decision { reason, ..decision }));
    }
    let reference = match inputs.sources.reference(&product, window).await {
        Ok(reference) => reference,
        Err(e) if near_end => {
            let reason = format!("{} did not answer by the commit window's last tenth: {e:#}", named.source);
            return Ok(Some(Decision { reason, abstained: true, ..decision }));
        }
        Err(e) => return Err(e).with_context(|| format!("reading {} {}'s reference", named.source, product.symbol)),
    };
    let Some(reference) = reference else {
        let reason = format!("{} published no reference data in the window, or only crossed quotes", named.source);
        return Ok(Some(Decision { reason, ..decision }));
    };
    let (answer, outside_bps) = judge(mid, (reference.lo, reference.hi), tolerance);
    let reason = format!("the mid lies {outside_bps} bps outside the reference range, which tolerates {tolerance}");
    Ok(Some(Decision { reference: Some(reference), outside_bps: Some(outside_bps), answer, reason, ..decision }))
}

/// The mid of `command`'s quote that `named` names: a `Prices` command for its market holding a quote of its source
/// and contract at its time, whose mid the log spells as `named` does (`Fixed`'s `Display`, the form the log
/// serializes), so one logged quote is named one way only. None when it holds none.
pub(crate) fn held(command: &Sequenced, named: &Named) -> Option<Fixed> {
    let Command::Prices { market, quotes } = &command.cmd else { return None };
    if *market != named.market {
        return None;
    }
    let quote = quotes.iter().find(|quote| {
        quote.source == named.source
            && quote.contract.as_deref().unwrap_or_default() == named.contract
            && quote.mid.to_string() == named.mid
            && u64::try_from(quote.ts).is_ok_and(|ts| ts == named.ts)
    })?;
    Some(quote.mid)
}

/// Whether `mid` lies more than `tolerance_bps` outside `[lo, hi]` (`mid < lo` and `(lo - mid) * 10_000 > tol * lo`, or
/// `mid > hi` and `(mid - hi) * 10_000 > tol * hi`), in exact arithmetic on the engine's decimals, and how far outside,
/// in whole basis points of the nearer end.
pub(crate) fn judge(mid: Fixed, (lo, hi): (Fixed, Fixed), tolerance_bps: u16) -> (Answer, i64) {
    let tolerance = i128::from(tolerance_bps);
    let (gap, base) = match mid {
        mid if mid < lo => (lo.raw().checked_sub(mid.raw()), lo.raw()),
        mid if mid > hi => (mid.raw().checked_sub(hi.raw()), hi.raw()),
        _ => return (Answer::Inside, 0),
    };
    // A gap too large to scale is far past any tolerance.
    let scaled = gap.and_then(|gap| gap.checked_mul(BPS));
    let outside = scaled.is_none_or(|scaled| scaled > tolerance * base);
    let bps = scaled.map_or(i64::MAX, |scaled| i64::try_from(scaled / base).unwrap_or(i64::MAX));
    (if outside { Answer::Outside } else { Answer::Inside }, bps)
}

/// The window of `window_secs` either side of the quote time `ts`, in milliseconds.
/// Error cases:
/// - the time is past the range of milliseconds
fn window_of(ts: u64, window_secs: u32) -> anyhow::Result<Window> {
    let ts = Millis::try_from(ts).context("the quote's time is out of range")?;
    let half = Millis::from(window_secs) * 1_000;
    Ok(Window { from: ts.saturating_sub(half), to: ts.saturating_add(half) })
}
