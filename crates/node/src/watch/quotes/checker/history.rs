//! Each poll's reads of the suspects' published histories: of the suspects whose history is published and not yet read,
//! one a venue, the one asked for least lately by the watcher's clock, those never asked for before any and, among
//! those, the one furthest outside the record first, so whatever the other reads do, each due suspect of a venue is
//! read within one poll for each of that venue's due, and a quote far outside is not held behind a run of nearer ones;
//! the venues read at once, under one deadline of `HISTORY_WAIT` for them all, so a poll waits that long at most. One
//! read a venue keeps a venue's pace its own: a read the venue's adapter allows finishes within the deadline, where
//! reads sharing the pace would each run past it and start again at every poll. A suspect whose history no venue reads
//! is judged at once, as reading nothing.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::time::Duration;

use engine_core::types::Millis;
use futures_util::future::join_all;
use tokio::time::{Instant, timeout_at};
use tracing::warn;

use crate::vote::sources::{Sources, product_of};
use crate::watch::quotes::check::{self, Second, Suspect};
use crate::watch::quotes::checker::Checker;
use crate::watch::quotes::checker::settle::Fate;

/// How long one poll waits for its reads of published history, all together: the longest read an adapter allows is
/// Massive's quotes then its bars, up to 20 pages each at its pace of one request every 600 ms, about 24 s, which this
/// leaves room for the venue's answers within.
const HISTORY_WAIT: Duration = Duration::from_secs(60);

impl Checker {
    /// Reads the published history of the suspects of `suspects` due a read at the agreed block's time `time`, in
    /// seconds, and gives each suspect's step: none for one whose history puts it outside, which goes on, and for every
    /// other its fate this poll, kept while its history is unread or unpublished, or a failed read.
    pub(super) async fn histories(&self, suspects: &mut [Suspect], time: u64) -> Vec<Option<anyhow::Result<Fate>>> {
        let now_ms = Millis::try_from(time).unwrap_or(Millis::MAX).saturating_mul(1_000);
        let mut due: Vec<usize> = (0..suspects.len())
            .filter(|at| suspects[*at].progress.history.is_none() && now_ms >= suspects[*at].published_at())
            .collect();
        due.sort_by_cached_key(|at| {
            let tried = suspects[*at].progress.history_tried_ms;
            (tried, tried.is_none().then(|| Reverse(check::outside_bps(&suspects[*at]))), *at)
        });
        let mut venues = BTreeSet::new();
        due.retain(|at| self.venue_of(&suspects[*at]).is_none_or(|venue| venues.insert(venue)));
        let tried = self.clock.now_ms();
        for at in &due {
            suspects[*at].progress.history_tried_ms = Some(tried);
        }
        let deadline = Instant::now() + HISTORY_WAIT;
        let reads = join_all(
            due.iter().map(|at| timeout_at(deadline, check::second(&self.sources, &self.venues, &suspects[*at]))),
        )
        .await;
        let mut steps: Vec<Option<anyhow::Result<Fate>>> =
            suspects.iter().map(|suspect| suspect.progress.history.is_none().then_some(Ok(Fate::Keep))).collect();
        for (at, read) in due.into_iter().zip(reads) {
            let suspect = &mut suspects[at];
            steps[at] = match read {
                Err(_) => {
                    warn!(seq = suspect.seq, market = suspect.market, "the published history did not answer in time");
                    Some(Ok(Fate::Keep))
                }
                Ok(read) => judged(suspect, read),
            };
        }
        steps
    }

    /// The `[quotes.sources]` section whose venue `suspect`'s history is read from; none where no read goes out, for a
    /// source with no product or a venue the watcher does not read.
    fn venue_of(&self, suspect: &Suspect) -> Option<&'static str> {
        let product = product_of(&self.venues, &suspect.source, suspect.market, suspect.contract.as_deref())?;
        Sources::section(product.venue).filter(|_| self.sources.reads(product.venue))
    }
}

/// `suspect`'s step once its history's read gives `read`: none for one the history puts outside, which goes on.
fn judged(suspect: &mut Suspect, read: anyhow::Result<Second>) -> Option<anyhow::Result<Fate>> {
    match read {
        Err(e) => Some(Err(e)),
        Ok(Second::Outside(reference)) => {
            suspect.progress.history = Some((reference.lo.to_string(), reference.hi.to_string()));
            None
        }
        Ok(Second::Inside(reference)) => Some(Ok(Fate::End(format!(
            "the quote lies within its source's published history, {} to {}",
            reference.lo, reference.hi
        )))),
        Ok(Second::Unjudged(why)) => {
            warn!(
                seq = suspect.seq,
                market = suspect.market,
                source = suspect.source,
                "a quote outside the watcher's record cannot be checked on published history: {why}"
            );
            Some(Ok(Fate::End(format!("its published history cannot judge it: {why}"))))
        }
    }
}
