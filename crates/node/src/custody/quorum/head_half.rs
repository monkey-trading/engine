//! The ML-DSA half a log head's post carried, which an off-chain checker verifies (`log_heads::pq`). `LogHeads` emits
//! the half in the head's `HeadPosted` or `HeadPostedV2` log, whoever relayed the head and however, so each provider
//! finds the blocks stamped with the head's posting time and reads the head's logs there. The caller reads the stored
//! hash through the quorum: a log whose bytes hash to it is the posted half, so one honest provider finds it, and the
//! first that does answers. A provider whose logs show no such bytes fails its read: `LogHeads` never emits a half
//! that is not the one whose hash it stores.

use alloy::primitives::{Address, B256, keccak256};
use anyhow::{bail, ensure};
use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;

use super::Quorum;
use crate::custody::evm::{BlockRef, VaultReader};

impl<R: VaultReader + Sync> Quorum<R> {
    /// The ML-DSA half of head `seq` of signer epoch `epoch` that `contract` holds, posted at block time `posted_at`,
    /// in seconds, at or before block `at`, whose keccak-256 `pq_hash` the caller read through the quorum: the bytes of
    /// the first provider's log that hash to it.
    /// Error cases:
    /// - no provider shows a log of the head whose bytes hash to `pq_hash`
    pub(crate) async fn posted_half(
        &self,
        contract: Address,
        (epoch, seq): (u64, u64),
        posted_at: u64,
        at: BlockRef,
        pq_hash: B256,
    ) -> anyhow::Result<Vec<u8>> {
        let mut answers: FuturesUnordered<_> = self
            .providers
            .iter()
            .enumerate()
            .map(|(i, (name, reader))| async move {
                let read = async {
                    self.qualified(i)?;
                    let (from, to) = blocks_at(reader, posted_at, at.number).await?;
                    let posts = reader.head_posts(contract, (epoch, seq), from, to).await?;
                    let half = posts.into_iter().find(|post| post.pq_hash == pq_hash).map(|post| post.half);
                    let Some(half) = half else { bail!("no log of the head names the stored hash") };
                    ensure!(keccak256(&half) == pq_hash, "the head's log carries bytes that are not the stored half");
                    Ok(half.to_vec())
                };
                read.await.map_err(|e| format!("{name}: {e:#}"))
            })
            .collect();
        let mut failures = Vec::new();
        while let Some(answer) = answers.next().await {
            match answer {
                Ok(half) => return Ok(half),
                Err(failure) => failures.push(failure),
            }
        }
        bail!("no provider showed the ML-DSA half of log head {seq} of signer epoch {epoch}: {failures:?}")
    }
}

/// The blocks `reader` stamps with `posted_at`, at or below block `upper`: the whole run of them, from the first
/// whose time is at least it to the last whose time is at most it, as several blocks share a second on a chain whose
/// blocks are sub-second; found by doubling back from `upper` and then halving.
/// Error cases:
/// - a header read fails, or no block at or below `upper` is stamped `posted_at`
async fn blocks_at(reader: &impl VaultReader, posted_at: u64, upper: u64) -> anyhow::Result<(u64, u64)> {
    ensure!(time_at(reader, upper).await? >= posted_at, "the head's posting time is after block {upper}");
    // Double back from `upper` until a block is stamped before `posted_at`: the first stamped at or after it is above
    // `earlier` and at or below `later`.
    let (mut earlier, mut later, mut step) = (None, upper, 1u64);
    while later > 0 {
        let probe = upper.saturating_sub(step);
        if time_at(reader, probe).await? < posted_at {
            earlier = Some(probe);
            break;
        }
        later = probe;
        step = step.saturating_mul(2);
    }
    let first = match earlier {
        // Every block down to the chain's first is stamped at or after it.
        None => later,
        Some(mut low) => {
            let mut high = later;
            while high - low > 1 {
                let mid = low + (high - low) / 2;
                if time_at(reader, mid).await? >= posted_at { high = mid } else { low = mid }
            }
            high
        }
    };
    ensure!(time_at(reader, first).await? == posted_at, "no block at or below {upper} is stamped {posted_at}");
    // The last stamped at or before it is at or above `first` and below the first block stamped after it.
    if time_at(reader, upper).await? <= posted_at {
        return Ok((first, upper));
    }
    let (mut low, mut high) = (first, upper);
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if time_at(reader, mid).await? <= posted_at { low = mid } else { high = mid }
    }
    Ok((first, low))
}

/// Block `number`'s time, in seconds, as `reader` gives its header.
/// Error cases:
/// - the header read fails or names another block
async fn time_at(reader: &impl VaultReader, number: u64) -> anyhow::Result<u64> {
    Ok(crate::custody::quorum::last_header(reader.headers(number, number).await?, number)?.timestamp)
}

#[cfg(test)]
mod tests;
