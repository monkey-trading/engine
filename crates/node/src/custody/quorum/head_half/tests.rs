//! The posted ML-DSA half: found in a direct call and in one made through another contract, by one honest provider
//! however the others answer; reported malformed only by a strict majority; and the blocks stamped with the posting
//! time found by doubling back and halving.

use alloy::primitives::{Address, B256, Bytes, keccak256};

use super::*;
use crate::custody::chain::BlockLink;
use crate::custody::evm::{Finality, HeadPost, StakingEvent, VaultDeposit, VaultIdentity};
use crate::log_heads::{Head, HeadV2, Hold};

/// Block `n`'s time: two blocks a second, so blocks `2t` and `2t + 1` are stamped `1_000 + t`.
fn time_of(number: u64) -> u64 {
    1_000 + number / 2
}

/// A provider whose chain stamps blocks as `time_of` says, up to block 400, and whose posts are `posts`, or an
/// error when `None`; it counts its header reads.
#[derive(Clone)]
struct Provider {
    posts: Option<Vec<HeadPost>>,
    header_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl VaultReader for Provider {
    async fn identity(&self) -> anyhow::Result<VaultIdentity> {
        Ok(VaultIdentity { chain_id: 31_337, token: Some(Address::repeat_byte(1)) })
    }

    async fn finality(&self) -> anyhow::Result<Finality> {
        anyhow::bail!("not read")
    }

    async fn headers(&self, from: u64, to: u64) -> anyhow::Result<Vec<BlockLink>> {
        self.header_reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        anyhow::ensure!(to <= 400, "no block {to}");
        Ok((from..=to)
            .map(|number| BlockLink {
                number,
                hash: B256::from(alloy::primitives::U256::from(number)),
                parent_hash: B256::ZERO,
                timestamp: time_of(number),
            })
            .collect())
    }

    async fn deposits(&self, _from: u64, _to: u64) -> anyhow::Result<Vec<VaultDeposit>> {
        anyhow::bail!("not read")
    }

    async fn deposit_count(&self, _at: BlockRef) -> anyhow::Result<u64> {
        anyhow::bail!("not read")
    }

    async fn staking_events(&self, _from: u64, _to: BlockRef) -> anyhow::Result<Vec<StakingEvent>> {
        anyhow::bail!("not read")
    }

    async fn head_posts(
        &self,
        _contract: Address,
        _head: (u64, u64),
        from: u64,
        to: u64,
    ) -> anyhow::Result<Vec<HeadPost>> {
        anyhow::ensure!((from, to) == (300, 301), "the posts are read at the blocks stamped 1,150 alone");
        self.posts.clone().ok_or_else(|| anyhow::anyhow!("the provider is down"))
    }
}

/// A v2 head's `postV2` call carrying `pq` as its ML-DSA half.
fn direct_call(pq: &[u8]) -> Vec<u8> {
    let head = HeadV2 {
        head: Head { seq: 9, link: B256::repeat_byte(9) },
        parent: None,
        turn: 20_400,
        position: 0,
        release: B256::repeat_byte(0x33),
        generation: 5,
        stamp: 1,
        signed_at: 2,
        hold: Hold::Live,
        confirmer: Address::ZERO,
        block_number: 0,
        block_hash: B256::ZERO,
    };
    head.calldata(&format!("0x{}", "11".repeat(65)), &engine_wire::encode_pq_signature(pq)).unwrap()
}

fn half() -> Vec<u8> {
    (0..HALF_BYTES).map(|i| (i % 251) as u8 + 1).collect()
}

fn quorum(answers: [Option<Vec<HeadPost>>; 3]) -> Quorum<Provider> {
    let providers = answers
        .into_iter()
        .enumerate()
        .map(|(i, posts)| (format!("provider-{i}"), Provider { posts, header_reads: Default::default() }))
        .collect();
    Quorum::new(providers).unwrap()
}

/// The head's post as `provider` shows it: the stored hash, and `input` as its transaction.
fn post(input: Option<Vec<u8>>) -> HeadPost {
    HeadPost { pq_hash: keccak256(half()), input: input.map(Bytes::from) }
}

const AT: BlockRef = BlockRef { number: 400, hash: B256::ZERO };

/// The half as `quorum` reads it, its providers admitted by the identity read every caller makes first.
async fn read(quorum: &Quorum<Provider>) -> anyhow::Result<PostedHalf> {
    quorum.identity().await?;
    quorum.posted_half(Address::repeat_byte(7), (1, 9), 1_150, AT, keccak256(half())).await
}

#[test]
fn the_half_is_found_in_a_direct_call_and_in_one_made_through_another_contract() {
    let direct = direct_call(&half());
    assert_eq!(find_half(&direct, keccak256(half())), Some(half()));
    let wrapped = [&[0xaa; 37][..], &direct, &[0xbb; 70]].concat();
    assert_eq!(find_half(&wrapped, keccak256(half())), Some(half()));
    // A half of another length, as junk a forger posts, is no window of 3,309 bytes.
    let junk = direct_call(b"not an ML-DSA-65 signature");
    assert_eq!(find_half(&junk, keccak256(b"not an ML-DSA-65 signature")), None);
    assert_eq!(find_half(&direct, keccak256(b"another half")), None);
}

#[tokio::test]
async fn one_honest_provider_finds_the_half_however_the_others_answer() {
    let honest = Some(vec![post(Some(direct_call(&half())))]);
    let lying = Some(vec![post(Some(direct_call(&[0x5a; HALF_BYTES])))]);
    for answers in [[honest.clone(), lying.clone(), lying.clone()], [None, None, honest.clone()]] {
        assert_eq!(read(&quorum(answers)).await.unwrap(), PostedHalf::Found(half()));
    }
}

#[tokio::test]
async fn only_a_strict_majority_reports_a_post_with_no_half() {
    let without = Some(vec![post(Some(direct_call(b"not an ML-DSA-65 signature")))]);
    let unreturned = Some(vec![post(None)]);
    assert_eq!(read(&quorum([without.clone(), without.clone(), None])).await.unwrap(), PostedHalf::Malformed);
    for answers in
        [[without.clone(), None, None], [without.clone(), unreturned.clone(), unreturned], [None, None, None]]
    {
        assert!(read(&quorum(answers)).await.is_err(), "fewer than two providers showed the post without a half");
    }
    // A post whose event names another hash is not the head's.
    let other = Some(vec![HeadPost { pq_hash: keccak256(b"another half"), input: Some(direct_call(&half()).into()) }]);
    assert!(read(&quorum([other.clone(), other.clone(), other])).await.is_err());
}

#[tokio::test]
async fn the_posting_blocks_are_found_by_doubling_back_and_halving() {
    let provider = Provider { posts: None, header_reads: Default::default() };
    assert_eq!(blocks_at(&provider, 1_150, 400).await.unwrap(), (300, 301));
    let reads = provider.header_reads.load(std::sync::atomic::Ordering::Relaxed);
    assert!(reads <= 24, "about twice the binary logarithm of the distance back: {reads}");
    assert_eq!(blocks_at(&provider, 1_200, 400).await.unwrap(), (400, 400), "the upper block's own time");
    assert_eq!(blocks_at(&provider, 1_000, 400).await.unwrap(), (0, 1), "the chain's first blocks");
    assert!(blocks_at(&provider, 1_201, 400).await.is_err(), "a time after the block read at");
}
