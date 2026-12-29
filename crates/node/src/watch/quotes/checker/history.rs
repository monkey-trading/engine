//! Each poll's reads of the suspects' published histories: of the suspects whose history is published and not yet read,
//! those asked for least lately by the watcher's clock first, those never asked for before any, at most
//! `HISTORIES_PER_POLL`, so whatever the other reads do, each due suspect is read within one poll for every
//! `HISTORIES_PER_POLL` due; read at once, under one deadline of `HISTORY_WAIT` for them all, so a poll waits that long
//! at most.

use std::time::Duration;

use engine_core::types::Millis;
use futures_util::future::join_all;
use tokio::time::{Instant, timeout_at};
use tracing::warn;

use crate::watch::quotes::check::{self, Second, Suspect};
use crate::watch::quotes::checker::Checker;
use crate::watch::quotes::checker::settle::Fate;

/// The most suspects whose published history one poll reads.
const HISTORIES_PER_POLL: usize = 4;
/// How long one poll waits for its reads of published history, all together.
const HISTORY_WAIT: Duration = Duration::from_secs(30);

impl Checker {
    /// Reads the published history of the suspects of `suspects` due a read at the agreed block's time `time`, in
    /// seconds, and gives each suspect's step: none for one whose history puts it outside, which goes on, and for every
    /// other its fate this poll, kept while its history is unread or unpublished, or a failed read.
    pub(super) async fn histories(&self, suspects: &mut [Suspect], time: u64) -> Vec<Option<anyhow::Result<Fate>>> {
        let now_ms = Millis::try_from(time).unwrap_or(Millis::MAX).saturating_mul(1_000);
        let mut due: Vec<usize> = (0..suspects.len())
            .filter(|at| suspects[*at].progress.history.is_none() && now_ms >= suspects[*at].published_at())
            .collect();
        due.sort_by_key(|at| (suspects[*at].progress.history_tried_ms, *at));
        due.truncate(HISTORIES_PER_POLL);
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
