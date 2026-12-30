//! The id of the operators' ML-DSA-65 key. At the watcher's start, it is the id the config gives, or else the id the
//! vault stores for its signer epoch. When a poll finds a new signer epoch, the watcher reads that epoch's id.

use std::cell::RefCell;
use std::collections::BTreeSet;

use alloy::primitives::{Address, Bytes, address};
use alloy::sol_types::SolCall;
use anyhow::bail;
use engine_core::eip712::B256;
use engine_core::types::AccountId;

use super::copy::DOMAIN;
use super::poll::{config, ticks, watcher};
use crate::custody::{BlockRef, Observed, PostedCheckpoint};
use crate::test_support::scratch_dir;
use crate::watch::chain::WatchChain;
use crate::watch::config::FollowSection;
use crate::watch::following::{KeyUnrecorded, operator_key_id};
use crate::watch::prove::posted::signerPqAtEpochCall;

/// The vault the watcher reads.
const VAULT: Address = address!("1111111111111111111111111111111111111111");
/// The signer epoch in force at the agreed block.
const EPOCH: u64 = 3;

/// A vault at `address` that stores `key_id` for signer epoch `EPOCH`, or that stores no key ids where `key_id` is
/// none, and the view calls the watcher made of it.
struct Vault {
    address: Address,
    key_id: Option<B256>,
    reads: RefCell<Vec<(&'static str, Address, u64)>>,
}

impl WatchChain for Vault {
    /// The agreed block 2,000 under signer epoch `EPOCH`, as a watcher's start reads it.
    async fn observe(&self) -> anyhow::Result<Observed> {
        Ok(observed())
    }

    /// No posted checkpoint, in any window of a start's walk.
    async fn checkpoints(&self, _: u64, to: u64, _: BlockRef) -> anyhow::Result<(Vec<PostedCheckpoint>, BlockRef)> {
        Ok((Vec::new(), block(to)))
    }

    async fn header(&self, number: u64) -> anyhow::Result<BlockRef> {
        Ok(block(number))
    }

    async fn signers(&self, _: BlockRef, _: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        Ok([AccountId([0x51; 20])].into())
    }

    async fn stored(&self, _: BlockRef, _: u64) -> anyhow::Result<crate::checkpoints::store::StoredCheckpoint> {
        unreachable!("the key id is one view call")
    }

    async fn head_verdict(
        &self,
        _: BlockRef,
        _: (u64, (u64, B256)),
        _: Option<&engine_wire::PqPublicKey>,
    ) -> anyhow::Result<crate::watch::chain::HeadVerdict> {
        unreachable!("the key id is one view call")
    }

    async fn view_or_revert(
        &self,
        at: BlockRef,
        operation: &'static str,
        to: Address,
        data: Bytes,
    ) -> anyhow::Result<Option<Bytes>> {
        self.reads.borrow_mut().push((operation, to, at.number));
        let asked = signerPqAtEpochCall { epoch: EPOCH }.abi_encode();
        if to != self.address || data != asked {
            bail!("the vault answers only signerPqAtEpoch({EPOCH})");
        }
        // A vault deployed before it stored key ids has no such function, and the call reverts.
        Ok(self.key_id.map(|key_id| signerPqAtEpochCall::abi_encode_returns(&key_id).into()))
    }
}

#[tokio::test]
async fn the_key_id_is_the_configured_one_else_the_one_the_vault_records_for_its_signer_epoch() {
    let (configured, recorded) = (B256::repeat_byte(0xc1), B256::repeat_byte(0xd2));
    let vault = Vault { address: VAULT, key_id: Some(recorded), reads: RefCell::default() };

    let named = operator_key_id(&vault, &follow(Some(configured)), VAULT, &observed()).await.unwrap();
    assert_eq!(named, configured, "the configured id is taken as it is");
    assert!(vault.reads.borrow().is_empty(), "nothing is read for a configured id");

    let read = operator_key_id(&vault, &follow(None), VAULT, &observed()).await.unwrap();
    assert_eq!(read, recorded, "the id the vault records for the epoch in force");
    assert_eq!(*vault.reads.borrow(), [("watch_signer_pq", VAULT, 2_000)], "one view call, at the agreed block");

    let unrecorded = Vault { address: VAULT, key_id: Some(B256::ZERO), reads: RefCell::default() };
    let refused = operator_key_id(&unrecorded, &follow(None), VAULT, &observed()).await.unwrap_err();
    assert!(format!("{refused:#}").contains("records no ML-DSA-65 key for signer epoch 3"), "refused as {refused:#}");

    let older = Vault { address: VAULT, key_id: None, reads: RefCell::default() };
    let refused = operator_key_id(&older, &follow(None), VAULT, &observed()).await.unwrap_err();
    assert!(refused.is::<KeyUnrecorded>(), "a vault that stores no key ids stops the start: {refused:#}");
}

// The test's replay opens the copy in `block_in_place`, which a multi-threaded runtime alone takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_signer_epoch_moves_the_follower_to_its_key_with_no_restart() {
    let (operator, dir) = (scratch_dir("watch-key-epoch-operator"), scratch_dir("watch-key-epoch-data"));
    ticks(&operator, 2).await;
    let mut cfg = config(&dir);
    cfg.follow.pq_key_id = None;
    let recorded = B256::repeat_byte(0xd3);
    let vault = Vault { address: Address::from(DOMAIN.vault.0), key_id: Some(recorded), reads: RefCell::default() };
    // The helper's watcher follows signer epoch 1's key, and the vault has moved to epoch `EPOCH`.
    let mut following = watcher(&cfg, &operator, vault, 0);
    following.follow_epoch_key(&observed()).await;
    assert_eq!(following.key_epoch, EPOCH, "the watcher follows the new epoch");
    let follower = following.following.follower().expect("the copy is followed");
    assert_eq!(follower.operator_key_id(), Some(recorded), "the follower holds the new epoch's key id");
    assert_eq!(*following.chain.reads.borrow(), [("watch_signer_pq", Address::from(DOMAIN.vault.0), 2_000)]);

    following.follow_epoch_key(&observed()).await;
    assert_eq!(following.chain.reads.borrow().len(), 1, "the same epoch reads nothing again");

    let pinned_dir = scratch_dir("watch-key-epoch-pinned");
    let pinned_cfg = config(&pinned_dir);
    let vault = Vault { address: Address::from(DOMAIN.vault.0), key_id: Some(recorded), reads: RefCell::default() };
    let mut pinned = watcher(&pinned_cfg, &operator, vault, 0);
    pinned.follow_epoch_key(&observed()).await;
    assert_eq!(pinned.key_epoch, 1, "a configured key id is kept across epochs");
    assert_eq!(pinned.following.follower().unwrap().operator_key_id(), None, "the follower's key source is unchanged");
    assert!(pinned.chain.reads.borrow().is_empty());
}

// The test's replay opens the copy in `block_in_place`, which a multi-threaded runtime alone takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_read_of_a_new_epochs_key_keeps_the_old_key_and_reads_again_at_the_next_poll() {
    let (operator, dir) = (scratch_dir("watch-key-unread-operator"), scratch_dir("watch-key-unread-data"));
    ticks(&operator, 2).await;
    let mut cfg = config(&dir);
    cfg.follow.pq_key_id = None;
    // A vault at another address answers no view of the configured vault, so every read fails.
    let elsewhere = Vault { address: VAULT, key_id: Some(B256::repeat_byte(0xd4)), reads: RefCell::default() };
    let mut unread = watcher(&cfg, &operator, elsewhere, 0);
    unread.follow_epoch_key(&observed()).await;
    assert_eq!(unread.key_epoch, 1, "the old epoch's key is kept");
    assert_eq!(unread.following.follower().unwrap().operator_key_id(), None, "the follower's key source is unchanged");
    unread.follow_epoch_key(&observed()).await;
    assert_eq!(unread.chain.reads.borrow().len(), 2, "the next poll reads again");
}

#[tokio::test]
async fn a_start_over_a_vault_that_stores_no_key_ids_stops_and_asks_for_the_id() {
    let mut cfg = config(&scratch_dir("watch-key-unrecorded-data"));
    cfg.follow.pq_key_id = None;
    let older = Vault { address: Address::from(DOMAIN.vault.0), key_id: None, reads: RefCell::default() };
    let started = crate::watch::Watcher::open(&cfg, older, Default::default()).await;
    let refused = started.err().expect("the start stops rather than retrying");
    assert!(refused.is::<KeyUnrecorded>(), "refused as {refused:#}");
    assert!(format!("{refused:#}").contains("pq_key_id"), "the error says what to give: {refused:#}");
}

// ── Helpers ──

/// The agreed header of block `number`.
fn block(number: u64) -> BlockRef {
    BlockRef { number, hash: B256::repeat_byte(number as u8) }
}

/// The operators to follow, naming the key id `pq_key_id`.
fn follow(pq_key_id: Option<B256>) -> FollowSection {
    FollowSection {
        operators: vec!["https://operator.example".to_owned()],
        mirrors: Vec::new(),
        bucket: None,
        pq_key_id,
        danger_accept_invalid_certs: false,
    }
}

/// The agreed block 2,000, under signer epoch `EPOCH`.
fn observed() -> Observed {
    let at = block(2_000);
    Observed { at, time: 0, signer: AccountId([0x51; 20]), epoch: EPOCH, latest: None, head: None, finalized: Some(at) }
}
