//! The vault's latest settled checkpoint at a finalized block, past its challenge window with no hold on it or an
//! earlier checkpoint, below which the archive's ranges are fixed: a takeover's first start cuts the log back to the
//! vault's finalized checkpoint, a promotion sets aside a tail past the last posted head or cuts back to the checkpoint
//! it fixed, a strike refuses only checkpoints that are not settled, and a start refuses a log it does not hold, so
//! nothing at or below it is ever rewritten in the vault's history. A checkpoint not yet settled is published only as
//! its tail, under its own key. A copy may
//! still hold another history past an earlier checkpoint, as a returning operator's does until its follow sets its
//! superseded tail aside, so a range goes up from a copy only below such a checkpoint the copy itself holds, at the
//! vault's root.

use crate::checkpoints::{CheckpointChain, CheckpointRpc, View};

/// Where the uploader reads the vault's finalized checkpoint.
pub(crate) trait Finality {
    /// The seq and root of the vault's latest checkpoint past its challenge window at a finalized block, `None` before
    /// its first.
    /// Error cases:
    /// - the vault cannot be read
    async fn finalized(&self) -> anyhow::Result<Option<(u64, String)>>;

    /// How long after its posting a checkpoint stays inside its challenge window, which a range waits out besides the
    /// vault's finality; none for a vault without one.
    /// Error cases:
    /// - the vault cannot be read
    async fn challenge_window(&self) -> anyhow::Result<std::time::Duration> {
        Ok(std::time::Duration::ZERO)
    }
}

impl Finality for CheckpointRpc {
    /// Reads the store at the vault's finality through the checkpoint endpoint, as the checkpoint poster does.
    async fn finalized(&self) -> anyhow::Result<Option<(u64, String)>> {
        let at = self.observe(View::Finalized, &[]).await?;
        self.read_past_window(&at).await
    }

    /// Reads the store's `challengeWindow`, fixed at its deployment, through the checkpoint endpoint.
    async fn challenge_window(&self) -> anyhow::Result<std::time::Duration> {
        self.read_challenge_window().await
    }
}

/// Whether two spellings of a checkpoint's root name the same root.
pub(crate) fn same_root(a: &str, b: &str) -> bool {
    let parse = |root: &str| root.parse::<engine_core::eip712::B256>();
    matches!((parse(a), parse(b)), (Ok(a), Ok(b)) if a == b)
}
