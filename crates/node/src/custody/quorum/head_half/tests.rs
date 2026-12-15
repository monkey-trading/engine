//! The posted ML-DSA half: read from the head's log by one honest provider however the others answer, the first that
//! finds it answering; a log whose bytes are not the stored half is that provider's failed read; and the whole run of
//! blocks stamped with the posting time found by doubling back and halving, however many blocks share it.

use alloy::primitives::{Address, B256, Bytes, keccak256};

use super::*;
use crate::custody::chain::BlockLink;
use crate::custody::evm::{Finality, HeadPost, StakingEvent, VaultDeposit, VaultIdentity};

/// An ML-DSA-65 signature's length.
const HALF_BYTES: usize = engine_wire::PQ_SIGNATURE_BYTES;

/// A provider whose chain stamps `per_second` blocks with each second from 1,000 on, up to block 400, and whose logs of
/// the head are `posts`, or an error when `None`; one that `hangs` never answers the log read. It counts its header
/// reads, and asserts that the logs are read over the blocks `run` names.
#[derive(Clone)]
struct Provider {
    posts: Option<Vec<HeadPost>>,
    hangs: bool,
    per_second: u64,
    run: (u64, u64),
    header_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Provider {
    /// Block `number`'s time.
    fn time_of(&self, number: u64) -> u64 {
        1_000 + number / self.per_second
    }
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
                timestamp: self.time_of(number),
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
        if self.hangs {
            std::future::pending::<()>().await;
        }
        anyhow::ensure!((from, to) == self.run, "the logs are read over the blocks stamped with the posting time");
        self.posts.clone().ok_or_else(|| anyhow::anyhow!("the provider is down"))
    }
}

fn half() -> Vec<u8> {
    (0..HALF_BYTES).map(|i| (i % 251) as u8 + 1).collect()
}

/// A provider of two blocks a second, so the head posted at 1,150 is in blocks 300 and 301, whose logs are `posts`.
fn provider(posts: Option<Vec<HeadPost>>) -> Provider {
    Provider { posts, hangs: false, per_second: 2, run: (300, 301), header_reads: Default::default() }
}

fn quorum(providers: [Provider; 3]) -> Quorum<Provider> {
    let providers = providers.into_iter().enumerate().map(|(i, provider)| (format!("provider-{i}"), provider));
    Quorum::new(providers.collect()).unwrap()
}

/// The head's log as a provider shows it: the stored hash, and `half` as the bytes it carries.
fn post(half: Vec<u8>) -> HeadPost {
    HeadPost { pq_hash: keccak256(self::half()), half: Bytes::from(half) }
}

const AT: BlockRef = BlockRef { number: 400, hash: B256::ZERO };

/// The half as `quorum` reads it for the head posted at `posted_at`, its providers admitted by the identity read every
/// caller makes first.
async fn read(quorum: &Quorum<Provider>, posted_at: u64) -> anyhow::Result<Vec<u8>> {
    quorum.identity().await?;
    quorum.posted_half(Address::repeat_byte(7), (1, 9), posted_at, AT, keccak256(half())).await
}

#[tokio::test]
async fn one_honest_provider_shows_the_half_however_the_others_answer() {
    let honest = || provider(Some(vec![post(half())]));
    let lying = || provider(Some(vec![post(vec![0x5a; HALF_BYTES])]));
    for providers in [[honest(), lying(), lying()], [provider(None), provider(None), honest()]] {
        assert_eq!(read(&quorum(providers), 1_150).await.unwrap(), half());
    }
}

/// A log whose bytes do not hash to the stored half, or one naming another hash, is no answer: `LogHeads` never emits
/// a half other than the one whose hash it stores, so the read fails rather than finding the head forged.
#[tokio::test]
async fn a_log_whose_bytes_are_not_the_stored_half_is_a_failed_read() {
    let lying = || provider(Some(vec![post(vec![0x5a; HALF_BYTES])]));
    let other = || provider(Some(vec![HeadPost { pq_hash: keccak256(b"another half"), half: half().into() }]));
    let none = || provider(Some(Vec::new()));
    for providers in [[lying(), lying(), lying()], [other(), other(), other()], [none(), lying(), provider(None)]] {
        let failed = read(&quorum(providers), 1_150).await.unwrap_err();
        assert!(format!("{failed:#}").contains("no provider showed the ML-DSA half"), "{failed:#}");
    }
}

/// The first provider that shows the half answers: one that never answers holds nothing up.
#[tokio::test(start_paused = true)]
async fn the_first_provider_that_shows_the_half_answers() {
    let hanging = Provider { hangs: true, ..provider(None) };
    let honest = provider(Some(vec![post(half())]));
    let quorum = quorum([hanging, honest.clone(), honest]);
    let found = tokio::time::timeout(std::time::Duration::from_secs(1), read(&quorum, 1_150)).await;
    assert_eq!(found.expect("answered without the hanging provider").unwrap(), half());
}

#[tokio::test]
async fn the_posting_blocks_are_found_by_doubling_back_and_halving() {
    let provider = provider(None);
    assert_eq!(blocks_at(&provider, 1_150, 400).await.unwrap(), (300, 301));
    let reads = provider.header_reads.load(std::sync::atomic::Ordering::Relaxed);
    assert!(reads <= 24, "about twice the binary logarithm of the distance back: {reads}");
    assert_eq!(blocks_at(&provider, 1_200, 400).await.unwrap(), (400, 400), "the upper block's own time");
    assert_eq!(blocks_at(&provider, 1_000, 400).await.unwrap(), (0, 1), "the chain's first blocks");
    assert!(blocks_at(&provider, 1_201, 400).await.is_err(), "a time after the block read at");
}

/// Several blocks a second, as on Arbitrum: the search covers the whole run stamped with the head's posting time,
/// whichever of them holds the head's log, and a run the block read at cuts.
#[tokio::test]
async fn a_head_whose_block_shares_its_time_with_its_neighbours_is_found_in_the_whole_run() {
    // Five blocks a second: blocks 300 to 304 are stamped 1,060.
    let five = Provider { per_second: 5, run: (300, 304), ..provider(None) };
    assert_eq!(blocks_at(&five, 1_060, 400).await.unwrap(), (300, 304));
    assert_eq!(blocks_at(&five, 1_060, 302).await.unwrap(), (300, 302), "a run the block read at cuts");
    assert_eq!(blocks_at(&five, 1_000, 400).await.unwrap(), (0, 4), "the chain's first run");
    let posted = Provider { posts: Some(vec![post(half())]), ..five.clone() };
    assert_eq!(read(&quorum([posted.clone(), posted.clone(), posted]), 1_060).await.unwrap(), half());
}
