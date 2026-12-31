//! What the watcher's availability part reads and sends: views and the challenger's nonce voted at an agreed block, a
//! challenge's publish calls as each provider gives them, which the caller checks by rehashing, and the challenger's
//! transactions, sent to every provider, whose effect the caller confirms through voted views.

use alloy::primitives::{Address, B256, Bytes};

use crate::custody::BlockRef;

/// The rejections, as each provider gave them, of a transaction that every provider rejected. Unlike a broadcast that
/// a provider left unanswered, which the provider may hold, such a transaction went nowhere.
#[derive(Debug)]
pub(crate) struct BroadcastRefused(pub String);

impl std::fmt::Display for BroadcastRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the providers refused the transaction: {}", self.0)
    }
}

impl std::error::Error for BroadcastRefused {}

/// The watcher's availability chain access.
pub(crate) trait AvailabilityChain: Sync {
    /// The vault.
    fn vault(&self) -> Address;

    /// The view call `data` to `to`, voted at the agreed block `at` under `operation`.
    /// Error cases:
    /// - no quorum
    fn view(
        &self,
        at: BlockRef,
        operation: &'static str,
        to: Address,
        data: Bytes,
    ) -> impl Future<Output = anyhow::Result<Bytes>> + Send;

    /// The inputs of the calls that emitted challenge `id`'s `PiecesPublished` logs at `contract`, a list per
    /// publisher in chain order, as each provider that answers gives them: read from the challenge's opening to its
    /// deadline, `(opened, due)` in seconds, no further than block `to`.
    /// Error cases:
    /// - no provider answers
    fn published_calls(
        &self,
        contract: Address,
        id: u64,
        times: (u64, u64, u64),
    ) -> impl Future<Output = anyhow::Result<Vec<Vec<Bytes>>>> + Send;

    /// The gas `data` from `from` to `to` takes, the middle of the providers' estimates, once most providers find it
    /// succeeds; none, a refusal, only once most find it reverts.
    /// Error cases:
    /// - no strict majority of the providers agrees either way, as while some fail to answer
    fn estimate(
        &self,
        from: Address,
        to: Address,
        data: Bytes,
    ) -> impl Future<Output = anyhow::Result<Option<u64>>> + Send;

    /// The transactions `account` had sent as of the agreed block `at`, voted.
    /// Error cases:
    /// - no quorum
    fn nonce(&self, at: BlockRef, account: Address) -> impl Future<Output = anyhow::Result<u64>> + Send;

    /// The chain's gas price and priority fee: the median of each the providers answer, once a strict majority of them
    /// answer within a factor of two of it.
    /// Error cases:
    /// - the providers do not agree on either
    fn fees(&self) -> impl Future<Output = anyhow::Result<(u128, u128)>> + Send;

    /// Sends the signed transaction `raw` to every provider. A transaction that a provider already holds counts as
    /// taken.
    /// Error cases:
    /// - Every provider answered with a rejection. The error is `BroadcastRefused`, naming each rejection.
    /// - No provider took the transaction, and some provider did not answer. The error names the rejections and the
    ///   providers that did not answer.
    fn send(&self, raw: &Bytes) -> impl Future<Output = anyhow::Result<()>> + Send;

    /// Whether transaction `hash` took effect, and the block it landed in, from the receipt a strict majority of the
    /// providers show alike; none while no majority does. A hint alone: the caller confirms the effect through voted
    /// views.
    /// Error cases:
    /// - no provider answers
    fn landed(&self, hash: B256) -> impl Future<Output = anyhow::Result<Option<(bool, u64)>>> + Send;
}
