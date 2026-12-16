//! The head a start binds its log to past forged heads (`pq::start_anchor`): a `setSigner` that reinstalls the same pair
//! starts an empty epoch, and a forged head there, with no verified head, gives way to the newest verified head of the
//! pair's earlier epochs, which a log cut below refuses; another pair's epoch ends the walk.

use std::collections::BTreeMap;

use alloy::primitives::{Address, B256, Bytes, U256, keccak256};
use alloy::sol_types::SolCall;

use crate::log_heads::pq::{
    headsCall, headsReturn, pqCommitmentsCall, pqCommitmentsReturn, signerAtEpochCall, signerPqAtEpochCall,
    start_anchor, verifiedHeadsCall, verifiedHeadsReturn,
};
use crate::log_heads::{Head, check_rollback, pq_bytes};
use crate::standby_key::chain::AgreedBlock;
use crate::tee::EnclaveKey;

const LOG_HEADS: Address = Address::repeat_byte(0x11);
const VAULT: Address = Address::repeat_byte(0x22);
/// The starting key's address.
const SIGNER: Address = Address::repeat_byte(0x5e);
/// The digest every epoch's newest head commits to.
const DIGEST: [u8; 32] = [0x6d; 32];

/// One signer epoch: its pair, its newest head with the ML-DSA half its log carries, and its verified head.
#[derive(Clone)]
struct Epoch {
    signer: Address,
    pq_id: B256,
    newest: Option<(Head, Vec<u8>)>,
    verified: Option<Head>,
}

/// An agreed block over `epochs`.
struct Block(BTreeMap<u64, Epoch>);

impl AgreedBlock for Block {
    fn time(&self) -> u64 {
        0
    }

    fn number(&self) -> u64 {
        10
    }

    fn hash(&self) -> B256 {
        B256::ZERO
    }

    async fn call(&self, _operation: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        let epoch = |epoch: u64| self.0.get(&epoch).cloned().ok_or_else(|| anyhow::anyhow!("no epoch {epoch}"));
        let head = |head: Option<Head>| headsReturn {
            seq: head.map_or(0, |head| head.seq),
            link: head.map_or(B256::ZERO, |head| head.link),
            signedAt: 0,
            boundBlock: 0,
            postedAt: 0,
        };
        Ok(if let (Ok(call), true) = (signerAtEpochCall::abi_decode(&data), to == VAULT) {
            signerAtEpochCall::abi_encode_returns(&epoch(call.epoch)?.signer)
        } else if let (Ok(call), true) = (signerPqAtEpochCall::abi_decode(&data), to == VAULT) {
            signerPqAtEpochCall::abi_encode_returns(&epoch(call.epoch)?.pq_id)
        } else if let (Ok(call), true) = (headsCall::abi_decode(&data), to == LOG_HEADS) {
            headsCall::abi_encode_returns(&head(epoch(call.epoch)?.newest.map(|(head, _)| head)))
        } else if let (Ok(call), true) = (verifiedHeadsCall::abi_decode(&data), to == LOG_HEADS) {
            let verified = head(epoch(call.epoch)?.verified);
            verifiedHeadsCall::abi_encode_returns(&verifiedHeadsReturn {
                seq: verified.seq,
                link: verified.link,
                signedAt: 0,
                boundBlock: 0,
                postedAt: 0,
            })
        } else if let (Ok(call), true) = (pqCommitmentsCall::abi_decode(&data), to == LOG_HEADS) {
            let half = epoch(call.epoch)?.newest.map(|(_, half)| half).unwrap_or_default();
            pqCommitmentsCall::abi_encode_returns(&pqCommitmentsReturn {
                digest: B256::from(DIGEST),
                pqHash: keccak256(half),
            })
        } else {
            anyhow::bail!("the block answers no such call")
        }
        .into())
    }

    async fn posted_half(&self, _: Address, (epoch, _): (u64, u64), _: u64, _: B256) -> anyhow::Result<Vec<u8>> {
        let epoch = self.0.get(&epoch).cloned().ok_or_else(|| anyhow::anyhow!("no epoch {epoch}"))?;
        epoch.newest.map(|(_, half)| half).ok_or_else(|| anyhow::anyhow!("no post"))
    }
}

/// A head whose link is its seq's word.
fn head(seq: u64) -> Head {
    Head { seq, link: B256::from(U256::from(seq)) }
}

/// The test key's ML-DSA half over `DIGEST`, and a forger's.
fn signed() -> Vec<u8> {
    pq_bytes(&EnclaveKey::test_key().sign_pq(DIGEST).unwrap()).unwrap()
}

fn forged() -> Vec<u8> {
    vec![0x5a; engine_wire::PQ_SIGNATURE_BYTES]
}

/// The test key's pair, as the vault records it.
fn pair() -> (Address, B256) {
    (SIGNER, B256::from(EnclaveKey::test_key().pq_public_key().key_id()))
}

fn epoch(pair: (Address, B256), newest: Option<(Head, Vec<u8>)>, verified: Option<Head>) -> Epoch {
    Epoch { signer: pair.0, pq_id: pair.1, newest, verified }
}

/// The head a start of the test key binds to at `block`, the current epoch being its last.
async fn anchor(block: &Block) -> Option<(u64, Head)> {
    let (&current, last) = block.0.last_key_value().unwrap();
    let key = EnclaveKey::test_key();
    let current_head = last.newest.as_ref().map(|(head, _)| *head);
    start_anchor(block, (LOG_HEADS, VAULT), (SIGNER, Some(key.pq_public_key())), (current, current_head))
        .await
        .unwrap()
        .0
}

/// The same pair reinstalled: epoch 2's newest head is forged and it holds no verified head, so the start binds to
/// epoch 1's verified head, under its newest, which is forged too; a log cut below that head is refused.
#[tokio::test]
async fn a_forged_head_after_the_pair_is_reinstalled_gives_way_to_the_earlier_epochs_verified_head() {
    let (_guard, mut router) = crate::alerts::capture_until_dropped();
    let block = Block(BTreeMap::from([
        (1, epoch(pair(), Some((head(9), forged())), Some(head(7)))),
        (2, epoch(pair(), Some((head(12), forged())), None)),
    ]));
    assert_eq!(anchor(&block).await, Some((1, head(7))));
    let raised = router.take().iter().filter(|line| line.name == "log_head_pq_invalid").count();
    assert_eq!(raised, 2, "each epoch's forged head pages");
    let refused = check_rollback(head(7), 6, |_| Ok(None)).unwrap_err();
    assert!(format!("{refused:#}").contains("seqs 7..=7"), "a log cut below the verified head: {refused:#}");
    check_rollback(head(7), 7, |_| Ok(Some(head(7).link))).expect("a log holding it starts");
    // The earlier epoch's newest head, its signer's, binds the start ahead of its verified head.
    let block = Block(BTreeMap::from([
        (1, epoch(pair(), Some((head(9), signed())), Some(head(7)))),
        (2, epoch(pair(), Some((head(12), forged())), None)),
    ]));
    assert_eq!(anchor(&block).await, Some((1, head(9))));
}

/// The walk keeps to the starting pair: an earlier epoch of another key, or of the same address under another ML-DSA
/// key, ends it, and a current epoch another key signs starts none.
#[tokio::test]
async fn the_walk_ends_at_an_epoch_of_another_pair() {
    let other_key = (SIGNER, B256::repeat_byte(0x99));
    let other_signer = (Address::repeat_byte(0x0f), pair().1);
    for other in [other_key, other_signer] {
        let block = Block(BTreeMap::from([
            (1, epoch(pair(), Some((head(5), signed())), None)),
            (2, epoch(other, Some((head(9), signed())), Some(head(9)))),
            (3, epoch(pair(), Some((head(12), forged())), None)),
        ]));
        assert_eq!(anchor(&block).await, None, "{other:?}");
    }
    let block = Block(BTreeMap::from([
        (1, epoch(pair(), Some((head(5), signed())), Some(head(5)))),
        (2, epoch(other_signer, None, None)),
    ]));
    assert_eq!(anchor(&block).await, None, "another key's current epoch starts no walk");
}

/// Every page and resolution of `log_head_pq_invalid` is one episode, whatever epoch its head is in: the first head the
/// poster stands on after a start ends the pages the start raised for the epochs it walked back through.
#[tokio::test]
async fn the_first_head_the_poster_stands_on_ends_the_pages_for_walked_epochs() {
    let (_guard, mut router) = crate::alerts::capture_until_dropped();
    let block = Block(BTreeMap::from([
        (1, epoch(pair(), Some((head(9), forged())), Some(head(7)))),
        (2, epoch(pair(), Some((head(12), forged())), None)),
        (3, epoch(pair(), None, None)),
    ]));
    assert_eq!(anchor(&block).await, Some((1, head(7))));
    crate::log_heads::pq::Checks::default().stands(3);
    let lines: Vec<_> = router.take().into_iter().filter(|line| line.name == "log_head_pq_invalid").collect();
    let keys: std::collections::BTreeSet<_> = lines.iter().map(crate::alerts::AlertLine::key).collect();
    assert_eq!(keys.len(), 1, "one episode: {keys:?}");
    assert_eq!(lines.iter().filter(|line| line.severity.is_none()).count(), 1, "which the poster's head ends");
}

/// The start says whether it binds the log to the current head because its signer signed it: not when a forged current
/// head, here a held repeat of the verified head's seq and link, gives way to that verified head.
#[tokio::test]
async fn the_start_binds_to_the_current_head_as_signed_only_when_its_half_verifies() {
    let key = EnclaveKey::test_key();
    for (half, signed_current) in [(signed(), true), (forged(), false)] {
        let block = Block(BTreeMap::from([(2, epoch(pair(), Some((head(7), half)), Some(head(7))))]));
        let signer = (SIGNER, Some(key.pq_public_key()));
        let started = start_anchor(&block, (LOG_HEADS, VAULT), signer, (2, Some(head(7)))).await.unwrap();
        assert_eq!(started, (Some((2, head(7))), signed_current));
    }
}
