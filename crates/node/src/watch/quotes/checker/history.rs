//! The reads of the suspects' published histories, each on a task of its own so no poll waits on one. At each poll
//! the reads that finished are taken, each judging its suspect where the suspect still stands in the window it was
//! read for, and then each venue with no read in flight starts one: of its suspects whose history is published and not
//! yet read, the one asked for least lately by the watcher's clock, those never asked for before any and, among those,
//! the one furthest outside the record first (`check::outside`, as the suspects' cap ranks them), so whatever the other
//! reads do, each due suspect of a venue is read in its turn, and a quote far outside is not held behind a run of
//! nearer ones. One read a venue keeps a venue's pace its own, and a read may take `READ_TIMEOUT`, past what any
//! adapter's pages take however slowly the venue answers, so no read the adapter allows is cut off. A read in flight
//! lasts across polls but not past a restart, nor past its suspect. A suspect whose history no venue reads is judged at
//! once, as reading nothing. A check that would end a suspect is taken only under the class the current copy gives it
//! (`Checker::decided`).

use std::cmp::Reverse;
use std::sync::Arc;
use std::time::Duration;

use engine_core::types::Millis;
use futures_util::FutureExt;
use tokio::task::JoinHandle;
use tracing::warn;

use crate::vote::sources::{Product, Reference, Sources, Window};
use crate::watch::quotes::check::{self, Rules, Second, Suspect};
use crate::watch::quotes::checker::Checker;
use crate::watch::quotes::checker::settle::Fate;
use crate::watch::quotes::checker::suspects::{Quoted, quoted};

/// How long one read of published history may take: the longest an adapter's pages take, 64 of Coinbase's requests or
/// 40 of Massive's at its pace of 600 ms, with each answer allowed several seconds, is a few minutes.
const READ_TIMEOUT: Duration = Duration::from_secs(600);

/// A read of one suspect's published history in flight, stopped once dropped.
pub(super) struct Reading {
    /// The suspect's quote, and the window the read is of.
    pub quote: Quoted,
    window: Window,
    task: JoinHandle<anyhow::Result<Option<Reference>>>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What one poll does with a due suspect: judge it now, or leave it to a read.
enum Due {
    Judged(Second),
    Read(&'static str, Product),
}

impl Checker {
    /// Takes the reads of published history that finished and starts those now due, among `suspects` at the agreed
    /// block's time `time`, in seconds, by `rules`; gives each suspect's step: none for one whose history puts it
    /// outside, which goes on, and for every other its fate this poll, kept while its history is unread, unpublished or
    /// in flight, or a failed read.
    pub(super) async fn histories(
        &mut self,
        suspects: &mut [Suspect],
        (time, rules): (u64, &Rules),
    ) -> Vec<Option<anyhow::Result<Fate>>> {
        let mut steps: Vec<Option<anyhow::Result<Fate>>> =
            suspects.iter().map(|suspect| suspect.progress.history.is_none().then_some(Ok(Fate::Keep))).collect();
        let finished: Vec<&'static str> =
            self.reading.iter().filter(|(_, reading)| reading.task.is_finished()).map(|(venue, _)| *venue).collect();
        // A suspect a finished read judged waits for the next poll for another read.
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

    /// What `suspect`, due its history, needs: a read of its product, under the `[quotes.sources]` section of the
    /// product's venue; or none, judged at once, where its source has no product or a venue the watcher does not read.
    fn due(&self, suspect: &Suspect) -> Due {
        match check::history_of(&self.sources, &self.venues, suspect) {
            Ok(product) => match Sources::section(product.venue) {
                Some(section) => Due::Read(section, product),
                None => Due::Judged(Second::Unjudged("a venue whose history the watcher does not read")),
            },
            Err(second) => Due::Judged(second),
        }
    }

    /// `suspect`'s step once its history gives `second`: none for one the history puts outside, which goes on; one the
    /// history would end is ended only under the class the current copy gives it.
    fn judged(
        &mut self,
        suspect: &mut Suspect,
        second: anyhow::Result<Second>,
        rules: &Rules,
    ) -> Option<anyhow::Result<Fate>> {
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
                    "a quote outside the watcher's record cannot be checked on published history: {why}"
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
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(30), finished).await.expect("the reads finish");
    }
}

/// The published range of `product` in `window` that `sources` reads, within `READ_TIMEOUT`.
/// Error cases:
/// - the history cannot be read, or does not answer in time
async fn read(sources: Arc<Sources>, product: Product, window: Window) -> anyhow::Result<Option<Reference>> {
    match tokio::time::timeout(READ_TIMEOUT, sources.reference(&product, window)).await {
        Ok(read) => read,
        Err(_) => anyhow::bail!("the published history did not answer within {READ_TIMEOUT:?}"),
    }
}
