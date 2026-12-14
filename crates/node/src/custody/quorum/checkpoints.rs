//! The vault's checkpoint events through the quorum: a window's events bound to the hash of its last block.

use anyhow::ensure;
use futures_util::future::join_all;

use super::{Quorum, last_header};
use crate::custody::evm::{BlockRef, PostedCheckpoint, VaultReader};

impl<R: VaultReader + Sync> Quorum<R> {
    /// Identical `CheckpointPosted` sets over `from..=to.number`, each provider's read after its own header at
    /// the range's last block, voted as one answer and anchored to `to`'s hash.
    /// Error cases:
    /// - no quorum, or the winning endpoint differs from `to`, even for an empty response
    pub(super) async fn ranged_checkpoints(&self, from: u64, to: BlockRef) -> anyhow::Result<Vec<PostedCheckpoint>> {
        let answers = join_all(self.providers.iter().enumerate().map(|(i, (_, r))| async move {
            self.qualified(i)?;
            let header = last_header(r.headers(to.number, to.number).await?, to.number)?;
            let mut posted = r.checkpoints(from, to).await?;
            posted.sort_by_key(|event| (event.block, event.log_index));
            Ok((header.hash, posted))
        }))
        .await;
        let ((hash, posted), _) = self.vote("checkpoints", answers)?;
        ensure!(hash == to.hash, "checkpoint event range endpoint differs from its canonical hash");
        Ok(posted)
    }
}
