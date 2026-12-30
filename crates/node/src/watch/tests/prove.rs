//! A poll's proving against a real follower's copy: two kept heads that conflict proven before the copy reaches their
//! seq, a pair set aside taken again after a restart that holds neither head, and a false checkpoint a page names whose
//! posting no transaction carries paging once a search pass.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use alloy::consensus::TxEnvelope;
use alloy::eips::Decodable2718;
use alloy::primitives::{Address, B256, Bytes, U256, address};
use alloy::rpc::types::Filter;
use alloy::sol_types::{SolCall, SolValue};
use base64::Engine as _;
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;

use super::copy::{DOMAIN, checkpoints, open, signer};
use super::poll::{FALSE_ROOT, block, config, posted, ticks, watcher};
use crate::checkpoints::store::{CheckpointCall, postCheckpointCall};
use crate::custody::{BlockRef, Observed, PostedCheckpoint, Receipt};
use crate::log::CheckpointDomain;
use crate::log_heads::{Head, HeadV2, Hold, SignedHead};
use crate::tee::EnclaveKey;
use crate::test_support::{capture_alerts_and_resolutions, scratch_dir};
use crate::watch::WatchConfig;
use crate::watch::chain::{HeadVerdict, WatchChain};
use crate::watch::check::Held;
use crate::watch::config::ProveSection;
use crate::watch::prove::Prover;
use crate::watch::prove::artefact::{commitCall, strikeCall};
use crate::watch::prove::posted::{pqVerifierCall, signerAtEpochCall, signerPqAtEpochCall, verifyCall};

const FAULT_PROOF: Address = address!("0x00000000000000000000000000000000000000f0");

/// A chain on which nothing a proof sends lands, whose agreed block and events a test scripts: what a poll's proving
/// sends is kept.
pub(super) struct Proving {
    pub observed: Observed,
    pub events: Vec<PostedCheckpoint>,
    pub sent: Mutex<Vec<Bytes>>,
    /// The posting transactions' inputs, and whether the vault names the test key as the signer of every epoch.
    pub inputs: Vec<(Option<Address>, Bytes)>,
    pub signs: bool,
    /// Whether every strike's simulation reverts.
    pub reverts: AtomicBool,
    /// Whether the vault's and its verifier's reads have no quorum, and how many of them were asked.
    pub unreadable: AtomicBool,
    pub reads: AtomicUsize,
    /// Whether the vault's verifier rejects every ML-DSA half.
    pub pq_rejects: AtomicBool,
    /// The ML-DSA key id the vault records for every epoch, when a test sets one.
    pub pq_key_id: Option<B256>,
    /// The first block at which the vault names the test key for each epoch: before it, no signer.
    pub begun_at: u64,
}

impl Proving {
    /// A chain at `observed` with nothing posted, on which the vault names the test key, as `signs` says.
    pub(super) fn new(observed: Observed, signs: bool) -> Self {
        Self {
            observed,
            events: Vec::new(),
            sent: Mutex::new(Vec::new()),
            inputs: Vec::new(),
            signs,
            reverts: AtomicBool::new(false),
            unreadable: AtomicBool::new(false),
            reads: AtomicUsize::new(0),
            pq_rejects: AtomicBool::new(false),
            pq_key_id: None,
            begun_at: 0,
        }
    }
}

impl WatchChain for Proving {
    async fn observe(&self) -> anyhow::Result<Observed> {
        Ok(self.observed)
    }

    async fn checkpoints(&self, from: u64, to: u64, _: BlockRef) -> anyhow::Result<(Vec<PostedCheckpoint>, BlockRef)> {
        Ok((self.events.iter().filter(|event| (from..=to).contains(&event.block)).copied().collect(), block(to)))
    }

    async fn header(&self, number: u64) -> anyhow::Result<BlockRef> {
        Ok(block(number))
    }

    async fn signers(&self, _: BlockRef, _: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        Ok([signer()].into())
    }

    async fn stored(&self, _: BlockRef, _: u64) -> anyhow::Result<crate::checkpoints::store::StoredCheckpoint> {
        Ok(crate::checkpoints::store::StoredCheckpoint::absent())
    }

    async fn head_verdict(
        &self,
        _: BlockRef,
        _: (u64, (u64, B256)),
        _: Option<&PqPublicKey>,
    ) -> anyhow::Result<HeadVerdict> {
        anyhow::bail!("no head is checked")
    }

    async fn view(&self, at: BlockRef, _: &'static str, _: Address, data: Bytes) -> anyhow::Result<Bytes> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        anyhow::ensure!(!self.unreadable.load(Ordering::Relaxed), "no quorum");
        // The vault's signer of each epoch from `begun_at`, its key id and its verifier, which accepts every ML-DSA half.
        if self.signs {
            if signerAtEpochCall::abi_decode(&data).is_ok() {
                let signer =
                    if at.number < self.begun_at { Address::ZERO } else { EnclaveKey::test_key().address().into() };
                return Ok(signer.abi_encode().into());
            }
            if signerPqAtEpochCall::abi_decode(&data).is_ok() {
                return Ok(self.pq_key_id.unwrap_or(B256::repeat_byte(0x99)).abi_encode().into());
            }
            if pqVerifierCall::abi_decode(&data).is_ok() {
                return Ok(Address::repeat_byte(0xd5).abi_encode().into());
            }
            if verifyCall::abi_decode(&data).is_ok() {
                let verdict = if self.pq_rejects.load(Ordering::Relaxed) { [0xff; 4] } else { verifyCall::SELECTOR };
                return Ok(alloy::primitives::FixedBytes::<4>::from(verdict).abi_encode().into());
            }
        }
        // The fault proof's and the store's zero state: no commitment, no struck epoch, no reward.
        Ok(Bytes::from(vec![0; 192]))
    }

    async fn balance(&self, _: BlockRef, _: Address) -> anyhow::Result<U256> {
        Ok(U256::from(10u64).pow(U256::from(18u64)))
    }

    async fn emitting_inputs(&self, _: &Filter, _: Address) -> anyhow::Result<(Vec<(Option<Address>, Bytes)>, bool)> {
        Ok((self.inputs.clone(), true))
    }

    async fn mined_nonce(&self, _: BlockRef, _: Address) -> anyhow::Result<u64> {
        Ok(0)
    }

    async fn estimate_gas(&self, _: (Address, Address), _: Bytes) -> anyhow::Result<u64> {
        Ok(100_000)
    }

    async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        Ok((1, 0))
    }

    async fn send_raw(&self, raw: &Bytes) -> anyhow::Result<()> {
        let decoded = TxEnvelope::decode_2718(&mut raw.as_ref())?;
        let TxEnvelope::Eip1559(signed) = decoded else { anyhow::bail!("an EIP-1559 transaction") };
        self.sent.lock().unwrap().push(signed.tx().input.clone());
        Ok(())
    }

    async fn receipt(&self, _: B256) -> anyhow::Result<Option<Receipt>> {
        Ok(None)
    }

    async fn simulate(&self, _: (Address, Address), _: Bytes, _: u64) -> anyhow::Result<Result<Bytes, Bytes>> {
        Ok(if self.reverts.load(Ordering::Relaxed) { Err(Bytes::new()) } else { Ok(Bytes::new()) })
    }
}

/// The agreed block 2,000, for signer epoch 1, whose latest checkpoint is `latest`.
pub(super) fn observed(latest: Option<(u64, B256)>) -> Observed {
    Observed {
        at: block(2_000),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest,
        head: None,
        finalized: Some(block(2_000)),
    }
}

/// A prover for the watcher configured by `cfg`, with a fresh key file in its data directory.
pub(super) fn prover(cfg: &WatchConfig) -> Prover {
    let key_file = cfg.data_dir.join("watcher.key");
    std::fs::write(&key_file, format!("0x{}", "55".repeat(32))).unwrap();
    let section = ProveSection {
        fault_proof: FAULT_PROOF,
        key_file,
        recipient: Address::repeat_byte(0xaa),
        min_balance: U256::ZERO,
        client: None,
    };
    let deployment = (DOMAIN.chain_id, Address::from(DOMAIN.vault.0), Address::ZERO);
    Prover::open(&section, deployment, (1_000, 0), &cfg.data_dir, &[]).unwrap()
}

/// A v2 head of signer epoch 1 at `seq` whose link is `link`.
pub(super) fn head(seq: u64, link: u8) -> SignedHead {
    turn_head(seq, link, 7)
}

/// A v2 head of signer epoch 1 at `seq` whose link is `link`, signed in turn `turn`.
fn turn_head(seq: u64, link: u8, turn: u64) -> SignedHead {
    let head = HeadV2 {
        head: Head { seq, link: B256::repeat_byte(link) },
        parent: None,
        turn,
        position: 1,
        release: B256::ZERO,
        generation: 1,
        stamp: 0,
        signed_at: 1_000,
        hold: Hold::Live,
        confirmer: Address::ZERO,
        block_number: 0,
        block_hash: B256::ZERO,
    };
    let pq_signature = base64::engine::general_purpose::STANDARD.encode([link; 64]);
    SignedHead { epoch: 1, head, signature: format!("0x{}", "11".repeat(65)), pq_signature }
}

#[tokio::test]
async fn two_kept_heads_that_conflict_past_the_copys_tip_are_proven_without_waiting_for_their_commands() {
    let (operator, dir) = (scratch_dir("watch-prove-heads-operator"), scratch_dir("watch-prove-heads-data"));
    ticks(&operator, 4).await;
    let tip = open(&operator).last_seq().unwrap();
    let cfg = config(&dir);
    let chain = Proving::new(observed(None), false);
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    watcher.prover = Some(prover(&cfg));
    // A signer that withholds its commands past the copy's tip signed two links at one seq there.
    watcher.heads.keep(head(tip + 10, 1));
    watcher.heads.keep(head(tip + 10, 2));
    tokio::time::pause();
    watcher.prove(&observed(None)).await.unwrap();
    let sent = watcher.chain.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "the pair's commitment is sent at once: {sent:?}");
    assert!(commitCall::abi_decode(&sent[0]).is_ok());
}

#[tokio::test]
async fn a_false_checkpoint_whose_posting_no_transaction_carries_pages_once_a_search_pass() {
    let (operator, dir) = (scratch_dir("watch-prove-unread-operator"), scratch_dir("watch-prove-unread-data"));
    ticks(&operator, 12).await;
    let held = checkpoints(&operator);
    let tip = open(&operator).last_seq().unwrap();
    let false_seq = (0..tip).find(|seq| !held.iter().any(|(entry, _)| entry == seq)).expect("a seq with no entry");
    let observed = observed(Some((false_seq, FALSE_ROOT)));
    let events = vec![posted(false_seq, FALSE_ROOT, 10)];
    let cfg = config(&dir);
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Proving { events, ..Proving::new(observed, false) };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    watcher.prover = Some(prover(&cfg));
    for _ in 0..3 {
        let at = watcher.chain.observe().await.unwrap().at;
        watcher.scan.read(&watcher.chain, at, 1_000).await.unwrap();
        watcher.read_stored(&observed).await;
        watcher.judge(&observed).unwrap();
        watcher.prove(&observed).await.unwrap();
    }
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    let failed: Vec<_> = paged.iter().filter(|alert| alert["alert"] == "watch_proof_failed").collect();
    assert_eq!(failed.len(), 1, "one page for the pass, not one a poll: {paged:?}");
    assert!(failed[0].get("seq").is_none(), "paged under its epoch alone, which the epoch's proof ends");
    assert!(failed[0]["message"].contains(&format!("checkpoint {false_seq}")), "{:?}", failed[0]);
    assert!(watcher.chain.sent.lock().unwrap().is_empty(), "nothing is proven without the posting's signed form");
}

/// The store's call posting a checkpoint of signer epoch 1 at `seq` whose root and prefix are `byte`, signed by the
/// test key's ECDSA half, with a placeholder ML-DSA half the test chain's verifier accepts.
fn posting(seq: u64, byte: u8) -> postCheckpointCall {
    let mut call = postCheckpointCall {
        checkpoint: CheckpointCall {
            seq,
            root: B256::repeat_byte(byte),
            hasParent: true,
            parentSeq: seq - 1,
            parentRoot: B256::ZERO,
            prefix: B256::repeat_byte(byte),
            stamp: 1,
            inputs: B256::ZERO,
            epoch: 1,
            turn: 7,
            position: 1,
            release: B256::ZERO,
            generation: 1,
            sealLink: B256::repeat_byte(byte),
            points: B256::ZERO,
        },
        signature: Bytes::new(),
        pqSignature: Bytes::from(vec![byte; 3_309]),
    };
    let domain = CheckpointDomain { chain_id: DOMAIN.chain_id, vault: DOMAIN.vault };
    let decoded = crate::checkpoints::store::decoded(&call, domain);
    let (parent, v3) = (decoded.parent.unwrap(), decoded.v3.unwrap());
    let signed = EnclaveKey::test_key().sign_checkpoint_v3(domain, seq, &call.checkpoint.root.0, parent, &v3).unwrap();
    call.signature = signed.ecdsa.parse().unwrap();
    call
}

#[tokio::test]
async fn a_posting_past_the_copys_tip_that_conflicts_with_a_kept_head_is_proven_without_waiting_for_the_copy() {
    let (operator, dir) = (scratch_dir("watch-prove-ahead-operator"), scratch_dir("watch-prove-ahead-data"));
    ticks(&operator, 4).await;
    let tip = open(&operator).last_seq().unwrap();
    let seq = tip + 10;
    let forged = posting(seq, 0x66);
    let store = crate::checkpoints::store::address(DOMAIN.vault);
    let cfg = config(&dir);
    let chain = Proving {
        events: vec![posted(seq, forged.checkpoint.root, 10)],
        inputs: vec![(Some(store), forged.abi_encode().into())],
        ..Proving::new(observed(None), true)
    };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    watcher.prover = Some(prover(&cfg));
    let at = watcher.chain.observe().await.unwrap().at;
    watcher.scan.read(&watcher.chain, at, 1_000).await.unwrap();
    // The operator's head at the seq names another link; the copy, which the operator withholds, never reaches it.
    watcher.heads.keep(head(seq, 1));
    tokio::time::pause();
    watcher.prove(&observed(None)).await.unwrap();
    let sent = watcher.chain.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "the pair's commitment is sent: {sent:?}");
    assert!(commitCall::abi_decode(&sent[0]).is_ok());
}

#[tokio::test]
async fn a_pair_set_aside_is_taken_again_after_a_restart_whose_evidence_holds_neither_artefact() {
    let (operator, dir) = (scratch_dir("watch-prove-aside-operator"), scratch_dir("watch-prove-aside-data"));
    ticks(&operator, 4).await;
    let tip = open(&operator).last_seq().unwrap();
    let cfg = config(&dir);
    let chain = || Proving { reverts: AtomicBool::new(true), ..Proving::new(observed(None), false) };
    tokio::time::pause();
    let mut watcher = watcher(&cfg, &operator, chain(), 0);
    watcher.prover = Some(prover(&cfg));
    // Two heads that name no turn, so their strike pays nothing and goes at once, and would revert.
    watcher.heads.keep(turn_head(tip + 10, 1, 0));
    watcher.heads.keep(turn_head(tip + 10, 2, 0));
    watcher.prove(&observed(None)).await.unwrap();
    assert!(watcher.chain.sent.lock().unwrap().is_empty(), "a strike that would revert is not sent");
    drop(watcher);

    // Restarted with the heads gone from its evidence, the watcher takes the pair again from what it kept of it.
    std::fs::remove_dir_all(cfg.data_dir.join("evidence")).unwrap();
    let mut restarted = super::poll::watcher(&cfg, &operator, chain(), 0);
    restarted.chain.reverts.store(false, Ordering::Relaxed);
    restarted.prover = Some(prover(&cfg));
    restarted.prove(&observed(None)).await.unwrap();
    let sent = restarted.chain.sent.lock().unwrap().clone();
    assert!(sent.iter().any(|input| strikeCall::abi_decode(input).is_ok()), "the pair is struck: {sent:?}");
}

/// A start refuses a challenger whose account is the one the proofs submit from, before it reads the chain or opens a
/// copy: two senders at one account would take each other's nonces.
#[tokio::test]
async fn a_start_refuses_a_challenger_that_shares_the_proofs_account() {
    let dir = scratch_dir("watch-shared-account");
    let mut cfg = config(&dir);
    let key_file = dir.join("watcher.key");
    std::fs::write(&key_file, format!("0x{}", "55".repeat(32))).unwrap();
    cfg.prove = Some(ProveSection {
        fault_proof: FAULT_PROOF,
        key_file: key_file.clone(),
        recipient: Address::repeat_byte(0xaa),
        min_balance: U256::ZERO,
        client: None,
    });
    cfg.availability = Some(crate::watch::availability::AvailabilityWatch {
        contract: Address::repeat_byte(0xa1),
        grace: std::time::Duration::from_secs(300),
        challenger: Some(crate::watch::availability::ChallengerSection { key_file: key_file.clone() }),
        responder: None,
    });
    let chain = Proving::new(observed(None), false);
    let opened = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::watch::Watcher::open(&cfg, chain, Default::default()),
    );
    let refused = match opened.await.expect("refused before the start reads the chain") {
        Ok(_) => panic!("a start whose challenger shares the proofs' account"),
        Err(e) => format!("{e:#}"),
    };
    assert!(refused.contains("[availability.challenger] names the account [prove] sends from"), "{refused}");
    // A key of its own passes the rule.
    let other = dir.join("challenger.key");
    std::fs::write(&other, format!("0x{}", "66".repeat(32))).unwrap();
    cfg.availability.as_mut().unwrap().challenger.as_mut().unwrap().key_file = other.clone();
    crate::watch::availability::apart(&cfg).unwrap();
    // The replay disputes' account is held apart from both.
    for shared in [key_file.clone(), other.clone()] {
        cfg.dispute = Some(crate::watch::dispute::DisputeWatch {
            contract: Address::repeat_byte(0xd1),
            key_file: shared,
            defend: false,
            prover: None,
            stand_in_prover_key_file: None,
        });
        let refused = format!("{:#}", crate::watch::availability::apart(&cfg).unwrap_err());
        assert!(refused.starts_with("[dispute] names the account"), "{refused}");
    }
    let own = dir.join("dispute.key");
    std::fs::write(&own, format!("0x{}", "77".repeat(32))).unwrap();
    cfg.dispute.as_mut().unwrap().key_file = own.clone();
    crate::watch::availability::apart(&cfg).unwrap();
    // The availability responder's account is held apart from every other.
    for shared in [key_file, other, own] {
        let responder = crate::watch::availability::ResponderSection { key_file: shared };
        cfg.availability.as_mut().unwrap().responder = Some(responder);
        let refused = format!("{:#}", crate::watch::availability::apart(&cfg).unwrap_err());
        assert!(refused.contains("[availability.responder]"), "{refused}");
    }
    let answering = dir.join("responder.key");
    std::fs::write(&answering, format!("0x{}", "88".repeat(32))).unwrap();
    cfg.availability.as_mut().unwrap().responder =
        Some(crate::watch::availability::ResponderSection { key_file: answering });
    crate::watch::availability::apart(&cfg).unwrap();
}
