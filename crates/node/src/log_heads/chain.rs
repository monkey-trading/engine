//! The chain access the log-head poster reads and posts through, and what a post attempt did.

use engine_wire::PqPublicKey;

use super::pq::Verdict;
use super::{Head, HeadV2, TurnHeads};
use crate::tee::HybridSignature;

/// Chain access the poster reads and posts through.
pub(crate) trait HeadsChain: Send + Sync {
    /// The vault's current signer epoch and its newest posted head, read through the custody RPC
    /// quorum at one agreed block.
    /// Error cases:
    /// - the quorum is lost or a read fails
    async fn posted(&self) -> anyhow::Result<(u64, Option<Head>)>;

    /// Relays one head, with both halves of its signature, under the poster's dedicated relayer, naming the
    /// previously accepted head it extends (`None` for the first post of the signer epoch). A send whose
    /// receipt is lost is safe: the next read detects the post, and the sender dedups an in-flight send.
    /// `Waiting` — a pending send still inside its bounded wait — is not progress: it neither
    /// paces nor proves anything.
    /// Error cases:
    /// - nonce allocation or the submission fails
    async fn post(
        &self,
        epoch: u64,
        head: Head,
        parent: Option<Head>,
        signature: &HybridSignature,
    ) -> anyhow::Result<PostOutcome>;

    /// While a turn of the schedule names the operator, what a v2 head binds and is checked against,
    /// read through the custody RPC quorum at one agreed block; `None` otherwise.
    /// Error cases:
    /// - the quorum is lost or a read fails
    async fn turn(&self) -> anyhow::Result<Option<TurnHeads>>;

    /// Relays one signed v2 head under the poster's relayer, as `post` relays a v1 head.
    /// Error cases:
    /// - as `post`
    async fn post_v2(&self, epoch: u64, head: &HeadV2, signature: &HybridSignature) -> anyhow::Result<PostOutcome>;

    /// The verdict on `head`, signer epoch `epoch`'s newest posted head, under `key`, the PQ key held for the epoch's
    /// signer (`pq::verdict`), read through the custody RPC quorum at one agreed block.
    /// Error cases:
    /// - as `pq::verdict`, or the quorum is lost
    async fn verdict(&self, epoch: u64, head: Head, key: Option<&PqPublicKey>) -> anyhow::Result<Verdict>;
}

/// What a post attempt did, so the poster paces and alarms on accepted sends only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PostOutcome {
    /// The signed head was handed to the endpoint.
    Accepted,
    /// A send is pending at the outstanding nonce and the bounded wait has not elapsed: nothing
    /// was sent.
    Waiting,
}
