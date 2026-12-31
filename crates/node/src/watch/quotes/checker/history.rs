//! This module reads the suspects' published histories, each on a task of its own, so that no poll waits on one.
//!
//! # Each poll
//!
//! A suspect's history counts as published once the agreed block's time is `PUBLICATION_MARGIN_MS` past the end of
//! the suspect's window (`Suspect::published_at`). The reads use `engine vote`'s adapters (`vote::sources`).
//!
//! At each poll, the checker first takes the reads that finished. Each finished read judges its suspect, while the
//! suspect still stands in the window that the read was for. Then each venue with no read in flight starts one. The
//! venue reads one of its suspects whose history is published and not yet read, chosen in this order:
//!
//! 1. Suspects never asked for come before any suspect asked for before. Among them, the one furthest outside the
//!    record comes first (`check::outside`), in the same way as the suspects' cap ranks them.
//! 2. Among the suspects asked for before, the one asked for least lately, by the watcher's clock, comes first.
//!
//! Whatever the other reads do, each due suspect of a venue is therefore read in its turn. A quote far outside is not
//! held behind a run of nearer ones. One read per venue keeps each venue at its own pace.
//!
//! # Limits
//!
//! A read has no deadline of its own, so no read that the adapter allows is cut off. The adapter bounds each read
//! (`read`). A read in flight lasts across polls, but not past a restart, and not past its suspect.
//!
//! A suspect whose history no venue reads is judged at once, as if the read found nothing. A check that would end a
//! suspect is taken only under the class that the current copy gives the suspect (`Checker::decided`).
//!
//! This module does not decide what happens to a suspect that its history puts outside. The checker's `settle` module
//! does that.

use std::cmp::Reverse;
use std::sync::Arc;

use engine_core::types::Millis;
use futures_util::FutureExt;
use tokio::task::JoinHandle;
use tracing::warn;

use crate::vote::sources::{Product, Reference, Sources, Window};
use crate::watch::quotes::check::{self, Rules, Second, Suspect};
use crate::watch::quotes::checker::Checker;
use crate::watch::quotes::checker::settle::Fate;
use crate::watch::quotes::checker::suspects::{Quoted, quoted};

/// A read of one suspect's published history in flight. Dropping it stops the read.
pub(super) struct Reading {
    /// The suspect's quote. `window` is the window that the read is for.
    pub quote: Quoted,
    window: Window,
    task: JoinHandle<anyhow::Result<Option<Reference>>>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What one poll does with a due suspect. It either judges the suspect at once, or leaves it to a read.
enum Due {
    Judged(Second),
    Read(&'static str, Product),
}

impl Checker {
    /// Takes the reads of published history that finished, and starts the reads that are due. Works over `suspects`,
    /// at the agreed block's time `time` in seconds, under `rules`. Returns each suspect's step for this poll:
    ///
    /// - `None` for a suspect whose history puts it outside, which goes on;
    /// - `Some(Ok(Fate::Keep))` while its history is unread, unpublished or in flight;
    /// - the fate that a finished read or an immediate judgement gives. A failed read gives an error, which leaves the
    ///   suspect stored.
    pub(super) async fn histories(
        &mut self,
        suspects: &mut [Suspect],
        (time, rules): (u64, &Rules),
    ) -> Vec<Option<anyhow::Result<Fate>>> {
        let mut steps: Vec<Option<anyhow::Result<Fate>>> =
            suspects.iter().map(|suspect| suspect.progress.history.is_none().then_some(Ok(Fate::Keep))).collect();
        let finished: Vec<&'static str> =
            self.reading.iter().filter(|(_, reading)| reading.task.is_finished()).map(|(venue, _)| *venue).collect();
        // A suspect that a finished read judged waits until the next poll for another read.
        let mut read_now = Vec::new();
        for venue in finished {
            let Some(mut reading) = self.reading.remove(venue) else { continue };
            let Some(read) = (&mut reading.task).now_or_never() else { continue };
            let read = read.unwrap_or_else(|e| Err(anyhow::anyhow!("the read's task ended: {e}")));
            let at = suspects.iter().position(|suspect| {
                quoted(suspect) == reading.quote
                    && suspect.window() == reading.window
                    && suspect.progress.history.is_none()
            });
            if let Some(at) = at {
                let second = read.and_then(|reference| check::second(&suspects[at], reference));
                steps[at] = self.judged(&mut suspects[at], second, rules);
                read_now.push(at);
            }
        }
        let now_ms = Millis::try_from(time).unwrap_or(Millis::MAX).saturating_mul(1_000);
        let mut due: Vec<usize> = (0..suspects.len())
            .filter(|at| suspects[*at].progress.history.is_none() && now_ms >= suspects[*at].published_at())
            .filter(|at| !read_now.contains(at))
            .filter(|at| !self.reading.values().any(|reading| reading.quote == quoted(&suspects[*at])))
            .collect();
        due.sort_by_cached_key(|at| {
            let tried = suspects[*at].progress.history_tried_ms;
            (tried, tried.is_none().then(|| Reverse(check::outside(&suspects[*at]))), *at)
        });
        for at in due {
            match self.due(&suspects[at]) {
                Due::Judged(second) => steps[at] = self.judged(&mut suspects[at], Ok(second), rules),
                Due::Read(venue, _) if self.reading.contains_key(venue) => {}
                Due::Read(venue, product) => {
                    let suspect = &mut suspects[at];
                    suspect.progress.history_tried_ms = Some(self.clock.now_ms());
                    let (sources, window) = (self.sources.clone(), suspect.window());
                    let task = tokio::spawn(read(sources, product, window));
                    self.reading.insert(venue, Reading { quote: quoted(suspect), window, task });
                }
            }
        }
        steps
    }

    /// Returns what `suspect` needs once its history is due. That is a read of its product, under the
    /// `[quotes.sources]` section of the product's venue. Returns an immediate judgement instead when its source has
    /// no product, or when the watcher does not read the product's venue.
    fn due(&self, suspect: &Suspect) -> Due {
        match check::history_of(&self.sources, &self.venues, suspect) {
            Ok(product) => match Sources::section(product.venue) {
                Some(section) => Due::Read(section, product),
                None => Due::Judged(Second::Unjudged("a venue whose history the watcher does not read")),
            },
            Err(second) => Due::Judged(second),
        }
    }

    /// Returns `suspect`'s step once its history gives `second`. Returns `None` for a suspect that the history puts
    /// outside, which goes on. A suspect that the history would end is ended only under the class that the current
    /// copy gives it. A suspect whose history cannot judge it counts as unchecked once the copy confirms that it ends
    /// (`Checker::decided`).
    fn judged(
        &mut self,
        suspect: &mut Suspect,
        second: anyhow::Result<Second>,
        rules: &Rules,
    ) -> Option<anyhow::Result<Fate>> {
        // The flag records what this check of the history found. `Checker::decided` reads it as the suspect ends.
        suspect.progress.unjudged = matches!(second, Ok(Second::Unjudged(_)));
        let how = match second {
            Err(e) => return Some(Err(e)),
            Ok(Second::Outside(reference)) => {
                suspect.progress.history = Some((reference.lo.to_string(), reference.hi.to_string()));
                return None;
            }
            Ok(Second::Inside(reference)) => {
                format!("the quote lies within its source's published history, {} to {}", reference.lo, reference.hi)
            }
            Ok(Second::Unjudged(why)) => {
                warn!(
                    seq = suspect.seq,
                    market = suspect.market,
                    source = suspect.source,
                    "a quote outside the watcher's record cannot be checked on published history, so it counts as \
                     unchecked once the checked copy confirms the quote: {why}"
                );
                format!("its published history cannot judge it: {why}")
            }
        };
        Some(self.decided(suspect, rules, how))
    }

    /// Waits until every read in flight has finished, so a test's next poll takes each.
    #[cfg(test)]
    pub(super) async fn reads_finished(&self) {
        let finished = async {
            while !self.reading.values().all(|reading| reading.task.is_finished()) {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), finished).await.expect("the reads finish");
    }
}

/// Returns the published range of `product` in `window` that `sources` reads. The read has no deadline of its own,
/// because the adapter already bounds it:
///
/// - each request, with its answer read whole, has the adapter's timeout of 30 s;
/// - a read of Coinbase makes at most 65 requests, 64 of its trades and the rest of its candles;
/// - a read of any other venue makes at most 40 requests, 20 pages of quotes and 20 of bars;
/// - one read per venue is in flight, so each request waits at most 1.1 s for the venue's pace.
///
/// A read therefore ends within about 35 minutes, however slowly the venue answers. No deadline shorter than that cuts
/// off a read that the adapter allows.
/// Error cases:
/// - The history cannot be read.
async fn read(sources: Arc<Sources>, product: Product, window: Window) -> anyhow::Result<Option<Reference>> {
    sources.reference(&product, window).await
}
