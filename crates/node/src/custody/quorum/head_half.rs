//! The ML-DSA half a log head's post carried, which an off-chain checker verifies (`log_heads::pq`): each provider
//! finds the blocks stamped with the head's posting time, reads the head's posts there with their transactions, and
//! takes the 3,309 bytes the stored hash names from a post's input, a direct call's or one made through another
//! contract. The caller reads that hash through the quorum, so the bytes any one provider returns are the posted half
//! or nothing: one honest provider finds it. A post whose transaction holds no such bytes carries no ML-DSA-65
//! signature, which only a strict majority of the providers may report.

use alloy::primitives::{Address, B256, keccak256};
use anyhow::{bail, ensure};
use futures_util::future::join_all;

use super::Quorum;
use crate::custody::evm::{BlockRef, VaultReader};

/// An ML-DSA-65 signature's length.
const HALF_BYTES: usize = engine_wire::PQ_SIGNATURE_BYTES;
/// The longest transaction input searched for a half: a direct post is about 4 KB, and one made through another
/// contract a few times that.
const MAX_INPUT_BYTES: usize = 64 * 1024;

/// What the providers show of a log head's posted ML-DSA half.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PostedHalf {
    /// The posted half: bytes whose keccak-256 is the stored hash.
    Found(Vec<u8>),
    /// A strict majority returned the post's transaction and it holds no 3,309 bytes the stored hash names: the
    /// half posted is no ML-DSA-65 signature.
    Malformed,
}

impl<R: VaultReader + Sync> Quorum<R> {
    /// The ML-DSA half of head `seq` of signer epoch `epoch` that `contract` holds, posted at block time `posted_at`,
    /// in seconds, at or before block `at`, whose keccak-256 `pq_hash` the caller read through the quorum.
    /// Error cases:
    /// - no provider finds the half, and fewer than a strict majority return the post's transaction without one
    pub(crate) async fn posted_half(
        &self,
        contract: Address,
        (epoch, seq): (u64, u64),
        posted_at: u64,
        at: BlockRef,
        pq_hash: B256,
    ) -> anyhow::Result<PostedHalf> {
        let answers = join_all(self.providers.iter().enumerate().map(|(i, (_, reader))| async move {
            self.qualified(i)?;
            let (from, to) = blocks_at(reader, posted_at, at.number).await?;
            let mut returned = false;
            for post in reader.head_posts(contract, (epoch, seq), from, to).await? {
                let Some(input) = post.input.filter(|_| post.pq_hash == pq_hash) else { continue };
                ensure!(input.len() <= MAX_INPUT_BYTES, "a post's transaction input is too long to search");
                returned = true;
                if let Some(half) = find_half(&input, pq_hash) {
                    return Ok(Some(half));
                }
            }
            ensure!(returned, "no transaction of the head's post returned");
            Ok(None)
        }))
        .await;
        if let Some(half) = answers.iter().find_map(|answer| answer.as_ref().ok().cloned().flatten()) {
            return Ok(PostedHalf::Found(half));
        }
        if answers.iter().filter(|answer| matches!(answer, Ok(None))).count() >= self.required {
            return Ok(PostedHalf::Malformed);
        }
        let failures: Vec<String> = answers.iter().filter_map(|a| a.as_ref().err().map(|e| format!("{e:#}"))).collect();
        bail!("no provider showed the ML-DSA half of log head {seq} of signer epoch {epoch}: {failures:?}")
    }
}

/// The 3,309 bytes of `input` whose keccak-256 is `pq_hash`: a call carries its `bytes` arguments whole, so the half
/// is one window of `input`, wherever the call's encoding, or a contract that made it, put it.
pub(crate) fn find_half(input: &[u8], pq_hash: B256) -> Option<Vec<u8>> {
    input.windows(HALF_BYTES).find(|window| keccak256(window) == pq_hash).map(<[u8]>::to_vec)
}

/// The blocks `reader` stamps with `posted_at`, at or below block `upper`: from the first whose time is at least it
/// to the last whose time is at most it, found by doubling back from `upper` and then halving.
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
