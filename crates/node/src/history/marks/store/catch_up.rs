//! This module brings a member's marks cache up to date after the member starts from its replica.
//!
//! The member's cache stays empty until the catch-up runs. The marks task then imports, on a blocking thread, the cache
//! that the member's earlier turn left. It next seeds the provider history that the member fetched while it followed.
//! It then merges the marks that the member's replica folded while it followed. `run` drives this work. Until the work
//! succeeds, the cache's readers answer that the cache is not ready.
//!
//! This module does not fold the replica's marks. `marks::fold` folds them while the member follows.

use std::path::Path;
use std::sync::atomic::Ordering;

use anyhow::Context;
use rusqlite::TransactionBehavior;
use tracing::{debug, info, warn};

use crate::history::marks::backfill::lacks;
use crate::history::marks::fold::MarkFold;
use crate::history::marks::follow::Staged;
use crate::history::marks::store::{ChainAnchors, Store, discard_file, store};

/// How many folded buckets one merge transaction writes, 50,000, so that no single write holds the cache for long.
pub(crate) const MERGE_CHUNK: usize = 50_000;

impl Store {
    /// Makes this store's readers answer that the cache is not ready until `catch_up` has run.
    pub(crate) fn defer(&self) {
        self.ready.store(false, Ordering::Release);
    }

    /// Imports a member's earlier history into this cache, which holds nothing yet. The steps are:
    ///
    /// - import the cache at `prior`, which the member's earlier turn left;
    /// - validate the imported chains, and clear them if they fail validation, in the same way as a startup rebuilds
    ///   a cache that the host altered;
    /// - discard the file at `prior`;
    /// - seed the provider history staged in `folded`;
    /// - merge the buckets that the member's replica `folded` while it followed, `MERGE_CHUNK` at a time.
    ///
    /// The cache's readers are ready once this function succeeds.
    /// Error cases:
    /// - the import of the prior cache fails, as `import_prior` lists
    /// - the prior cache cannot be discarded
    /// - the staged history cannot be seeded
    /// - a staged market's backfill marker cannot be written
    /// - the cache's held buckets cannot be read
    /// - a merge fails
    /// - the clear fails
    pub(crate) fn catch_up(&mut self, prior: Option<&Path>, mut folded: Option<MarkFold>) -> anyhow::Result<()> {
        if let Some(prior) = prior {
            let imported = self.import_prior(prior).context("importing the prior marks cache")?;
            if let Err(e) = self.validate_chains() {
                warn!(alert = "marks_cache_rebuilt", "the prior marks cache fails validation and is rebuilt: {e:#}");
                self.clear().context("clearing the invalid prior marks")?;
            }
            discard_file(prior).with_context(|| format!("discarding the prior marks cache {}", prior.display()))?;
            info!(imported, "imported the prior marks cache");
        }
        if let Some(staged) = folded.as_mut().map(MarkFold::take_staged) {
            // Seed the staged history under the folded marks, in the same way as a running node's backfill goes in
            // before the live marks.
            self.take_staged(staged).context("seeding the provider history the member fetched while following")?;
        }
        if let Some((buckets, newest)) = folded.and_then(MarkFold::into_buckets) {
            for chunk in buckets.chunks(MERGE_CHUNK) {
                self.observe_buckets(chunk, newest).context("merging the marks the replica folded while following")?;
            }
            info!(buckets = buckets.len(), "merged the marks the replica folded while following");
        }
        self.ready.store(true, Ordering::Release);
        Ok(())
    }

    /// Seeds the provider history that a member fetched while it followed. Once the cache holds a market's whole
    /// depth, the function records the market's backfill as complete, so that the marks task fetches none of it
    /// again. A market that the import left short is left for the start's backfill.
    /// Error cases:
    /// - the seed or a marker cannot be written
    /// - the cache's held buckets cannot be read
    fn take_staged(&mut self, staged: Staged) -> anyhow::Result<()> {
        let Some(newest) = staged.done.iter().map(|done| done.at).max() else { return Ok(()) };
        let seeded = self.seed(&staged.rows, newest)?;
        let mut marked = 0;
        for done in &staged.done {
            if lacks(&self.held(done.market)?, &done.coverage, done.at)? {
                debug!(
                    market = done.market,
                    "the cache lacks provider history the follower did not fetch: left to the start"
                );
                continue;
            }
            self.mark_backfilled(done.market, done.source.venue.name(), &done.source.symbol, done.at, done.coverage)?;
            marked += 1;
        }
        info!(seeded, markets = marked, "seeded the provider history fetched while following");
        Ok(())
    }

    /// Deletes every row and backfill marker, and the anchors with them. The run key that the readers verify under is
    /// unchanged.
    /// Error cases:
    /// - the clear's transaction cannot start
    /// - the file holds a schema this code did not create
    /// - the delete fails
    /// - the clear cannot be committed
    pub(crate) fn clear(&mut self) -> anyhow::Result<()> {
        let tx =
            self.conn.transaction_with_behavior(TransactionBehavior::Immediate).context("starting a marks clear")?;
        store::check_schema(&tx, &self.schema, &self.path)?;
        tx.execute("DELETE FROM marks", []).context("clearing the marks")?;
        tx.execute("DELETE FROM backfilled", []).context("clearing the backfill markers")?;
        let mut anchors = self.anchors.lock().expect("the marks chain anchors are never poisoned");
        tx.commit().context("committing a marks clear")?;
        *anchors = ChainAnchors::default();
        Ok(())
    }
}
