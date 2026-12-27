//! How the voter keeps the copy's asset-class catalog. Each poll scans the copy's listings on from where the last scan
//! stopped, at most `SCAN_BYTES` of it, before it follows the challenges, so a long scan, as of a whole copy after a
//! restart with no catalog or once the copy is cut back, spreads over polls and holds up a reveal or any other step by
//! no more than that read. A decision waits until the catalog has read through the command it judges (`decide`).

use anyhow::anyhow;

use crate::vote::chain::VoteChain;
use crate::vote::voter::Voter;
use crate::vote::voter::episodes::Step;

/// The most bytes of the copy one poll scans: 256 MiB, about 9 MB a second at the default 30 s poll.
pub(super) const SCAN_BYTES: u64 = 256 << 20;

impl<C: VoteChain> Voter<C> {
    /// Scans the copy's listings on from where the last scan stopped, within the voter's budget, keeping the catalog
    /// when it moved.
    pub(super) async fn scan_copy(&mut self) {
        let (mut catalog, copy, budget) = (std::mem::take(&mut self.catalog), self.copy.clone(), self.scan_budget);
        let scanned = tokio::task::spawn_blocking(move || {
            let changed = catalog.scan(&copy, budget);
            (catalog, changed)
        })
        .await;
        let kept = match scanned {
            Ok((catalog, changed)) => {
                self.catalog = catalog;
                changed.and_then(|changed| if changed { self.store.save_catalog(&self.catalog) } else { Ok(()) })
            }
            Err(e) => {
                self.catalog = self.store.catalog();
                Err(anyhow!("the copy's scan stopped: {e}"))
            }
        };
        match kept {
            Ok(()) => self.succeeded(None, Step::Copy),
            Err(e) => self.failed(None, Step::Copy, &e),
        }
    }

    /// The voter, scanning at most `bytes` of the copy a poll.
    #[cfg(test)]
    pub(crate) fn with_scan_budget(mut self, bytes: u64) -> Self {
        self.scan_budget = bytes;
        self
    }

    /// The last command the catalog has read.
    #[cfg(test)]
    pub(crate) fn catalog_through(&self) -> Option<u64> {
        self.catalog.through()
    }
}
