//! The watcher's chain reads: the agreed block with the vault's latest checkpoint, signer and head at it, and the
//! vault's checkpoint events over a range, each by a strict majority of providers.

use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::sol_types::SolCall;
use anyhow::bail;

use super::*;
use crate::custody::chain::BlockLink;
use crate::custody::evm::{Finality, PostedHead, StakingEvent, VaultDeposit, VaultIdentity};

const CHAIN_ID: u64 = 42161;
const VAULT: Address = Address::repeat_byte(0x7a);
const LOG_HEADS: Address = Address::repeat_byte(0x10);
const SIGNER: Address = Address::repeat_byte(0x51);
const TIP: u64 = 501;
const FINAL: u64 = 490;

/// What a provider says of the vault.
#[derive(Clone)]
struct Provider {
    tip: u64,
    /// The vault's latest checkpoint, `(seq, root)`.
    latest: Option<(u64, B256)>,
    posted: Vec<PostedCheckpoint>,
    /// The latest seq a read gives from a state other than the one the store's records are read in, as one made
    /// while a node mines its next block can.
    seq_read: Option<u64>,
}

impl VaultReader for Provider {
    async fn identity(&self) -> anyhow::Result<VaultIdentity> {
        Ok(VaultIdentity { chain_id: CHAIN_ID, token: Some(Address::repeat_byte(0xc0)) })
    }

    async fn finality(&self) -> anyhow::Result<Finality> {
        Ok(Finality {
            head: self.tip,
            head_time: 0,
            tagged: Some(BlockRef { number: FINAL, hash: hash(FINAL) }),
            head_support: None,
        })
    }

    async fn headers(&self, from: u64, to: u64) -> anyhow::Result<Vec<BlockLink>> {
        Ok((from..=to)
            .map(|number| BlockLink {
                number,
                hash: hash(number),
                parent_hash: hash(number - 1),
                timestamp: 1_000 + number,
            })
            .collect())
    }

    async fn deposits(&self, _from: u64, _to: u64) -> anyhow::Result<Vec<VaultDeposit>> {
        bail!("the watcher reads no deposits")
    }

    async fn deposit_count(&self, _at: BlockRef) -> anyhow::Result<u64> {
        bail!("the watcher reads no deposit count")
    }

    async fn staking_events(&self, _from: u64, _to: BlockRef) -> anyhow::Result<Vec<StakingEvent>> {
        bail!("the watcher reads no staking events")
    }

    async fn latest_block(&self) -> anyhow::Result<(u64, B256)> {
        Ok((self.tip, hash(self.tip)))
    }

    async fn log_head(&self, contract: Address, _at: BlockRef) -> anyhow::Result<PostedHead> {
        anyhow::ensure!(contract == LOG_HEADS, "read another LogHeads contract");
        Ok(PostedHead { epoch: 2, head: Some((40, hash(40))) })
    }

    async fn checkpoints(&self, from: u64, to: BlockRef) -> anyhow::Result<Vec<PostedCheckpoint>> {
        Ok(self.posted.iter().filter(|event| (from..=to.number).contains(&event.block)).copied().collect())
    }

    async fn contract_call(&self, at: BlockRef, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        anyhow::ensure!(at.hash == hash(at.number), "a call at a block off the chain");
        let selector = &data[..4];
        if to == crate::checkpoints::store::address(AccountId(VAULT.0.0)) {
            anyhow::ensure!(selector == checkpointAtCall::SELECTOR, "an unexpected call of the checkpoint store");
            let seq = checkpointAtCall::abi_decode(&data)?.seq;
            let mut stored = self.latest.into_iter().chain(self.posted.iter().map(|event| (event.seq, event.root)));
            let record = stored.find(|(posted, _)| *posted == seq).map(|(_, root)| (root, SIGNER));
            let (root, signer) = record.unwrap_or((B256::ZERO, Address::ZERO));
            return Ok(checkpointAtCall::abi_encode_returns(&record_of(root, signer)).into());
        }
        anyhow::ensure!(to == VAULT, "a call of another contract");
        let answer = if selector == checkpointSignerCall::SELECTOR {
            checkpointSignerCall::abi_encode_returns(&SIGNER)
        } else if selector == hasCheckpointCall::SELECTOR {
            hasCheckpointCall::abi_encode_returns(&self.latest.is_some())
        } else if selector == latestSeqCall::SELECTOR {
            latestSeqCall::abi_encode_returns(&self.seq_read.or(self.latest.map(|(seq, _)| seq)).unwrap_or(0))
        } else if selector == signerAtEpochCall::SELECTOR {
            let call = signerAtEpochCall::abi_decode(&data)?;
            signerAtEpochCall::abi_encode_returns(&Address::repeat_byte(0x50 + u8::try_from(call.epoch)?))
        } else {
            bail!("an unexpected call")
        };
        Ok(answer.into())
    }
}

/// The store's record of a checkpoint of `root` accepted by `signer`, zero but for them.
fn record_of(root: B256, signer: Address) -> crate::checkpoints::store::StoredCheckpoint {
    crate::checkpoints::store::StoredCheckpoint {
        root,
        prefix: B256::ZERO,
        inputs: B256::ZERO,
        sealLink: B256::ZERO,
        points: B256::ZERO,
        release: B256::ZERO,
        signer,
        epoch: 0,
        position: 0,
        stamp: 0,
        turn: 0,
        generation: 0,
        postedAt: 0,
    }
}

fn hash(number: u64) -> B256 {
    B256::from(U256::from(number))
}

fn posted(seq: u64, block: u64) -> PostedCheckpoint {
    PostedCheckpoint { seq, root: hash(seq * 1_000), block, block_hash: hash(block), log_index: 0 }
}

/// A reader over three providers.
fn reader(providers: [Provider; 3]) -> WatchReader<Provider> {
    let providers = providers.into_iter().enumerate().map(|(i, provider)| (format!("p{i}"), provider)).collect();
    let quorum = Quorum::new(providers).unwrap().named("watch", false);
    WatchReader { quorum, vault: VAULT, log_heads: LOG_HEADS, chain_id: CHAIN_ID }
}

fn provider(latest: Option<(u64, B256)>) -> Provider {
    Provider { tip: TIP, latest, posted: vec![posted(7, 480), posted(8, 495)], seq_read: None }
}

#[tokio::test]
async fn one_agreed_block_shows_the_signer_the_latest_checkpoint_the_head_and_the_final_block() {
    let latest = Some((8, hash(8_000)));
    let observed = reader([provider(latest), provider(latest), provider(latest)]).observe().await.unwrap();
    assert_eq!(observed.at, BlockRef { number: TIP, hash: hash(TIP) });
    assert_eq!(observed.time, 1_000 + TIP);
    assert_eq!(observed.signer, AccountId(SIGNER.into()));
    assert_eq!((observed.epoch, observed.latest, observed.head), (2, latest, Some((40, hash(40)))));
    assert_eq!(observed.finalized, Some(BlockRef { number: FINAL, hash: hash(FINAL) }));
}

#[tokio::test]
async fn a_vault_with_no_checkpoint_shows_none_and_a_lying_minority_changes_nothing() {
    let none = reader([provider(None), provider(None), provider(None)]).observe().await.unwrap();
    assert_eq!(none.latest, None);
    let latest = Some((8, hash(8_000)));
    let liar = provider(Some((9, hash(9_999))));
    let outvoted = reader([provider(latest), liar.clone(), provider(latest)]).observe().await.unwrap();
    assert_eq!(outvoted.latest, latest, "one provider's false latest checkpoint cannot be read");
    let split = reader([provider(latest), liar, provider(Some((10, hash(1))))]);
    assert!(split.observe().await.is_err(), "a split vote answered");
}

/// Reads that straddle a block holding a new checkpoint never pair one checkpoint's seq with another's root: a seq
/// from the state before the posting takes its own root, and one from the state after it shows no latest checkpoint
/// while the records read do not hold it yet.
#[tokio::test]
async fn reads_straddling_a_posting_never_pair_one_checkpoints_seq_with_anothers_root() {
    let older = Provider { seq_read: Some(8), ..provider(Some((9, hash(9_000)))) };
    let observed = reader([older.clone(), older.clone(), older]).observe().await.unwrap();
    assert_eq!(observed.latest, Some((8, hash(8_000))), "the older seq takes its own root, not the newer one's");
    let newer = Provider { seq_read: Some(9), ..provider(Some((8, hash(8_000)))) };
    let observed = reader([newer.clone(), newer.clone(), newer]).observe().await.unwrap();
    assert_eq!(observed.latest, None, "a seq the records read do not hold shows no latest checkpoint");
    // A checkpoint posted with a zero root is posted all the same, and judged.
    let zero = provider(Some((9, B256::ZERO)));
    let observed = reader([zero.clone(), zero.clone(), zero]).observe().await.unwrap();
    assert_eq!(observed.latest, Some((9, B256::ZERO)), "a posted zero root");
}

#[tokio::test]
async fn the_events_of_a_range_are_the_majoritys_and_are_bound_to_the_ranges_last_block() {
    let to = BlockRef { number: 495, hash: hash(495) };
    let honest = provider(None);
    let mut hiding = provider(None);
    hiding.posted.retain(|event| event.seq != 8);
    let mut forging = provider(None);
    forging.posted.push(posted(9, 490));
    // The quorum admits a read only after the poll's identity read, which `observe` makes.
    let split = reader([honest.clone(), hiding, forging]);
    split.observe().await.unwrap();
    assert!(split.checkpoints(480, to).await.is_err(), "three different answers have no majority");
    let agreeing = reader([honest.clone(), honest.clone(), provider(None)]);
    agreeing.observe().await.unwrap();
    let events = agreeing.checkpoints(481, to).await.unwrap();
    assert_eq!(events.iter().map(|event| event.seq).collect::<Vec<_>>(), [8], "only the blocks of the range");
    let hidden = {
        let mut hiding = honest.clone();
        hiding.posted.clear();
        let outvoting = reader([hiding, honest.clone(), honest]);
        outvoting.observe().await.unwrap();
        outvoting.checkpoints(480, to).await.unwrap()
    };
    assert_eq!(hidden.len(), 2, "a provider that hides an event is outvoted");
}

#[tokio::test]
async fn a_window_whose_last_block_the_majority_holds_under_another_hash_is_refused() {
    let reader = reader([provider(None), provider(None), provider(None)]);
    reader.observe().await.unwrap();
    // The caller's block 495 is not the one the providers hold there: a fork, or a stale agreed block.
    let stale = BlockRef { number: 495, hash: B256::from([0xee; 32]) };
    let refused = reader.checkpoints(480, stale).await.unwrap_err();
    assert!(format!("{refused:#}").contains("differs from its canonical hash"), "refused as {refused:#}");
}

#[tokio::test]
async fn the_signer_of_each_epoch_is_read_at_the_agreed_block() {
    let reader = reader([provider(None), provider(None), provider(None)]);
    reader.observe().await.unwrap();
    let at = BlockRef { number: TIP, hash: hash(TIP) };
    let signers = reader.signers(at, 3).await.unwrap();
    assert_eq!(signers.len(), 3);
    assert!(signers.contains(&AccountId(Address::repeat_byte(0x51).into())));
}
