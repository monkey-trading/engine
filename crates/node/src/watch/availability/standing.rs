//! Every range published on chain whose posting the vault still holds, read whole at one agreed block: what `engine
//! replay --custody-config` takes the commands a log lacks from (`Replay::fill_from`).

use alloy::primitives::{Address, U256};
use anyhow::Context;
use tracing::warn;

use super::read::standing;
use super::{PUBLISHED, Watch, view};
use crate::availability::chain::{challengeCountCall, challengeOfCall, deadlineCall};
use crate::availability::published::{Origin, Published, read_back};
use crate::custody::BlockRef;
use crate::watch::availability::chain::AvailabilityChain;

/// The ranges `contract`'s range challenges published whose postings the vault holds at the agreed block `at`, each read back
/// from its publish calls as the first provider's answer that rehashes to the checkpoint's commitment gives it. A range
/// no provider gives, as one published through a wallet contract or past the read's bounds, is left out with a warning:
/// a replay fails for want of it only where the log lacks its commands.
/// Error cases:
/// - a read has no quorum
pub(crate) async fn standing_ranges(
    chain: &impl AvailabilityChain,
    contract: Address,
    at: BlockRef,
) -> anyhow::Result<Vec<Published>> {
    let deadline = view(chain, at, contract, deadlineCall {}).await?;
    let count = u64::try_from(view(chain, at, contract, challengeCountCall {}).await?).context("a challenge count")?;
    let store = Watch::store(chain);
    let mut ranges = Vec::new();
    for id in 1..=count {
        let challenge = view(chain, at, contract, challengeOfCall { id: U256::from(id) }).await?;
        if challenge.command
            || challenge.status != PUBLISHED
            || !standing(chain, at, store, Origin::of(&challenge)).await?
        {
            continue;
        }
        let opened = challenge.dueAt.saturating_sub(deadline);
        let read = chain.published_calls(contract, id, (opened, challenge.dueAt, at.number)).await;
        match read.map(|answers| answers.iter().find_map(|calls| read_back(id, &challenge, calls).ok())) {
            Ok(Some(range)) => ranges.push(range),
            Ok(None) => warn!(challenge = id, "no provider gave the range the challenge published: it fills nothing"),
            Err(e) => warn!(challenge = id, "the range the challenge published could not be read: {e:#}"),
        }
    }
    Ok(ranges)
}
