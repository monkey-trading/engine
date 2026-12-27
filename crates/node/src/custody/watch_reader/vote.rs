//! The price voter's reads through the custody providers (`vote::chain`): the latest block a strict majority agrees on,
//! found as the watcher finds it, with its agreed header's time, an account's balance voted there, and the highest block
//! a strict majority holds final; and a challenge's committed voters from every provider that answers, read in windows
//! of blocks over its commit window, which the caller checks by voted reads, complete once a strict majority of the
//! providers read the window whole. Its views, estimates, sends and receipts
//! are the watcher's availability part's.

use std::collections::BTreeSet;
use std::time::Duration;

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::rpc::types::{Filter, Log};
use anyhow::{Context, bail, ensure};
use futures_util::future::join_all;
use tracing::warn;

use crate::custody::evm::{BlockRef, VaultReader};
use crate::custody::rpc::VaultRpc;
use crate::custody::standby_keys::QuorumBlock;
use crate::custody::watch_reader::WatchReader;
use crate::custody::watch_reader::availability::block_at;
use crate::standby_key::chain::AgreedBlock;
use crate::vote::chain::{Committers, VoteChain};

/// `PriceVote`'s event for each commitment, whose indexed fields are the challenge and the voter.
const COMMITTED: &str = "Committed(uint256,address,uint256,uint256)";
/// The blocks one log read spans, within what providers that bound `eth_getLogs` take.
const LOG_WINDOW: u64 = 10_000;
/// The most windows one provider's read spans: three million blocks, past seven days at four blocks a second, the
/// longest commit period the contract takes.
const MAX_WINDOWS: u64 = 300;
/// The longest one provider's read may take before its answer is not waited for.
const SCAN_BUDGET: Duration = Duration::from_secs(60);

/// What the scan of a challenge's `Committed` events reads of one provider: a block's time and the logs a filter matches.
pub(crate) trait CommitLogs: Sync {
    /// The time of block `number`, in seconds.
    /// Error cases:
    /// - the read fails, or the provider has no such block
    fn time_of(&self, number: u64) -> impl Future<Output = anyhow::Result<u64>> + Send;

    /// The logs the provider says `filter` matches.
    /// Error cases:
    /// - the read fails
    fn logs_of(&self, filter: &Filter) -> impl Future<Output = anyhow::Result<Vec<Log>>> + Send;
}

impl CommitLogs for VaultRpc {
    async fn time_of(&self, number: u64) -> anyhow::Result<u64> {
        let header = self.headers(number, number).await?;
        header.first().map(|header| header.timestamp).with_context(|| format!("no header at block {number}"))
    }

    async fn logs_of(&self, filter: &Filter) -> anyhow::Result<Vec<Log>> {
        self.logs(filter).await
    }
}

impl VoteChain for WatchReader<VaultRpc> {
    async fn agreed(&self) -> anyhow::Result<(BlockRef, u64)> {
        let identity = self.quorum.identity().await?;
        ensure!(
            identity.chain_id == self.chain_id,
            "the custody quorum serves chain {}, not {}",
            identity.chain_id,
            self.chain_id
        );
        ensure!(identity.token.is_some(), "no vault answers on the custody quorum's chain");
        let (_, at) = self.quorum.posted_head(self.log_heads).await?;
        let block = QuorumBlock::at(&self.quorum, at).await?;
        Ok((at, block.time()))
    }

    async fn finalized(&self) -> anyhow::Result<Option<BlockRef>> {
        Ok(self.quorum.withdrawal_finality().await?.tagged)
    }

    async fn balance(&self, at: BlockRef, account: Address) -> anyhow::Result<U256> {
        WatchReader::balance(self, at, account).await
    }

    async fn committers(&self, contract: Address, id: u64, blocks: (u64, u64, u64)) -> anyhow::Result<Committers> {
        committers_from(&self.quorum.providers, contract, id, blocks).await
    }
}

/// Every voter any of `providers` shows committing in challenge `id` at `contract`, over `blocks` as `committed` reads
/// them: the union of the providers that answered within `SCAN_BUDGET`, with a warning naming those that did not, and
/// complete once a strict majority of them answered.
/// Error cases:
/// - no provider answers
async fn committers_from<R: CommitLogs>(
    providers: &[(String, R)],
    contract: Address,
    id: u64,
    blocks: (u64, u64, u64),
) -> anyhow::Result<Committers> {
    let answers = join_all(providers.iter().map(|(name, reader)| async move {
        (name.as_str(), tokio::time::timeout(SCAN_BUDGET, committed(reader, contract, id, blocks)).await)
    }))
    .await;
    let (mut voters, mut answered, mut failures) = (BTreeSet::new(), 0, Vec::new());
    for (provider, answer) in answers {
        match answer {
            Ok(Ok(found)) => {
                answered += 1;
                voters.extend(found);
            }
            Ok(Err(e)) => failures.push(format!("provider {provider}: {e:#}")),
            Err(_) => failures.push(format!("provider {provider}: the read passed {SCAN_BUDGET:?}")),
        }
    }
    if answered == 0 {
        bail!("no provider read challenge {id}'s commitments: {}", failures.join("; "));
    }
    if !failures.is_empty() {
        warn!(challenge = id, "some providers did not read the commitments: {}", failures.join("; "));
    }
    Ok(Committers { voters, complete: answered * 2 > providers.len() })
}

/// The voters `reader` shows committing in challenge `id` at `contract`, from block `from` to the first whose time
/// reaches `until`, no further than block `to`.
/// Error cases:
/// - a read fails, or the blocks pass `MAX_WINDOWS` windows
async fn committed<R: CommitLogs>(
    reader: &R,
    contract: Address,
    id: u64,
    (from, until, to): (u64, u64, u64),
) -> anyhow::Result<BTreeSet<Address>> {
    let last = block_at(until, to, |number| reader.time_of(number)).await?;
    let (signature, challenge) = (keccak256(COMMITTED), B256::from(U256::from(id)));
    let filter = Filter::new().address(contract).event_signature(signature).topic1(challenge);
    let (mut voters, mut low) = (BTreeSet::new(), from);
    for _ in 0..MAX_WINDOWS {
        if low > last {
            return Ok(voters);
        }
        let high = last.min(low.saturating_add(LOG_WINDOW - 1));
        for log in reader.logs_of(&filter.clone().from_block(low).to_block(high)).await? {
            // A provider's answer is held to the filter: what else it sends names no voter.
            if let [event, named, voter] = log.topics()
                && log.address() == contract
                && (*event, *named) == (signature, challenge)
            {
                voters.insert(Address::from_word(*voter));
            }
        }
        low = high + 1;
    }
    ensure!(low > last, "challenge {id}'s commit window spans more than {MAX_WINDOWS} windows of blocks");
    Ok(voters)
}

#[cfg(test)]
mod tests;
