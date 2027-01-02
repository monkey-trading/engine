//! A posted checkpoint's signed form is taken only from a direct call to the store, at its seq and root, whose ECDSA
//! half recovers the epoch's signer and whose ML-DSA half the vault's verifier accepts under the epoch's key id; an
//! unreadable posting pages once a pass and holds no proof back; a form held is read again once its event names another
//! block or its epoch's pair changes; and the keys a watcher refuses to submit from are the vault's signers and the
//! operator's admin key.

use crate::log::CheckpointDomain;
use crate::tee::EnclaveKey;
use crate::test_support::capture_alerts_and_resolutions;
use crate::watch::chain::Scan;
use crate::watch::prove::gather::{Operator, deployment_keys, operatorInEffectCall, registryCall};
use crate::watch::prove::posted::{
    self, Deployment, Place, Signers, pqVerifierCall, signerAtEpochCall, signerPqAtEpochCall,
};

use super::*;

const REGISTRY: Address = address!("0x00000000000000000000000000000000000000e0");
const ADMIN: Address = address!("0x00000000000000000000000000000000000000ad");
const VERIFIER: Address = address!("0x00000000000000000000000000000000000000d5");

fn domain() -> CheckpointDomain {
    CheckpointDomain { chain_id: 31_337, vault: AccountId(VAULT.0.0) }
}

fn deployment() -> Deployment {
    Deployment { chain_id: 31_337, vault: VAULT, store: store(), log_heads: Address::ZERO }
}

/// The store's call posting a checkpoint of epoch 2 at seq 10, with root 7s, signed on both halves by `key`.
fn call(key: &EnclaveKey) -> postCheckpointCall {
    let mut call = postCheckpointCall {
        checkpoint: CheckpointCall {
            seq: 10,
            root: B256::repeat_byte(7),
            hasParent: true,
            parentSeq: 9,
            parentRoot: B256::ZERO,
            prefix: B256::repeat_byte(7),
            stamp: 1,
            inputs: B256::ZERO,
            epoch: 2,
            turn: 7,
            position: 1,
            release: B256::ZERO,
            generation: 1,
            sealLink: B256::repeat_byte(7),
            points: B256::ZERO,
        },
        signature: Bytes::new(),
        pqSignature: Bytes::new(),
    };
    let decoded = crate::checkpoints::store::decoded(&call, domain());
    let (parent, v3) = (decoded.parent.unwrap(), decoded.v3.unwrap());
    let signed = key.sign_checkpoint_v3(domain(), 10, &call.checkpoint.root.0, parent, &v3).unwrap();
    call.signature = signed.ecdsa.parse().unwrap();
    call.pqSignature = engine_wire::decode_pq_signature(&signed.pq).unwrap().into();
    call
}

/// A chain whose vault names the test key's pair as epoch 2's signer, whose verifier holds its ML-DSA key, and whose
/// posting transactions are `inputs`.
fn chain(inputs: Vec<(Option<Address>, Bytes)>) -> Fake {
    let chain = Fake::default();
    let key = EnclaveKey::test_key();
    let key_id = B256::from(key.pq_public_key().key_id());
    chain.set_view(VAULT, signerAtEpochCall { epoch: 2 }, Address::from(key.address()).abi_encode());
    chain.set_view(VAULT, signerPqAtEpochCall { epoch: 2 }, key_id.abi_encode());
    chain.set_view(VAULT, pqVerifierCall {}, VERIFIER.abi_encode());
    chain.pq_keys.lock().unwrap().insert(key_id, key.pq_public_key().clone());
    *chain.inputs.lock().unwrap() = inputs;
    chain
}

/// The signed form the posting at seq 10, root 7s, reads as.
async fn read(chain: &Fake) -> Option<Signed> {
    let place = Place::Block(B256::repeat_byte(1));
    let mut signers = Signers::default();
    posted::checkpoint(chain, deployment(), (10, B256::repeat_byte(7)), place, (&observed(100, 0), &mut signers))
        .await
        .unwrap()
        .map(|(form, _)| form)
}

#[tokio::test]
async fn a_direct_call_signed_on_both_halves_by_the_epochs_signer_is_taken() {
    let honest = call(&EnclaveKey::test_key());
    let chain = chain(vec![(Some(store()), honest.abi_encode().into())]);
    assert_eq!(read(&chain).await, Some(Signed::checkpoint(&honest, Source::Vault)));
}

#[tokio::test]
async fn a_post_through_another_contract_is_not_taken() {
    let honest = call(&EnclaveKey::test_key());
    let chain = chain(vec![(Some(OTHER), honest.abi_encode().into())]);
    assert_eq!(read(&chain).await, None);
}

#[tokio::test]
async fn another_seq_or_root_is_not_taken() {
    let mut moved = call(&EnclaveKey::test_key());
    moved.checkpoint.seq = 11;
    let mut rooted = call(&EnclaveKey::test_key());
    rooted.checkpoint.root = B256::repeat_byte(8);
    let chain = chain(vec![(Some(store()), moved.abi_encode().into()), (Some(store()), rooted.abi_encode().into())]);
    assert_eq!(read(&chain).await, None);
}

#[tokio::test]
async fn a_call_that_does_not_check_while_too_few_providers_read_in_full_shows_no_absence() {
    let forged = call(&EnclaveKey::from_secret(&[0x44; 32]));
    let chain = chain(vec![(Some(store()), forged.abi_encode().into())]);
    *chain.conclusive.lock().unwrap() = false;
    let place = Place::Block(B256::repeat_byte(1));
    let read = posted::checkpoint(
        &chain,
        deployment(),
        (10, B256::repeat_byte(7)),
        place,
        (&observed(100, 0), &mut Signers::default()),
    )
    .await;
    assert!(read.is_err(), "the read fails, so a search goes on, rather than showing the posting is not there");
}

#[tokio::test]
async fn a_call_another_key_signed_is_not_taken() {
    let forged = call(&EnclaveKey::from_secret(&[0x44; 32]));
    let chain = chain(vec![(Some(store()), forged.abi_encode().into())]);
    assert_eq!(read(&chain).await, None);
}

#[tokio::test]
async fn an_ml_dsa_half_the_vaults_verifier_refuses_is_not_taken_and_an_honest_answer_beside_it_is() {
    let honest = call(&EnclaveKey::test_key());
    let mut paired = honest.clone();
    paired.pqSignature =
        call(&EnclaveKey::from_secrets(&[0x43; 32], &[0x45; 32], [0x43; 32], &[0x43; 32]).unwrap()).pqSignature;
    let chain = chain(vec![(Some(store()), paired.abi_encode().into())]);
    assert_eq!(read(&chain).await, None, "a provider's other ML-DSA half under the right ECDSA half");
    *chain.inputs.lock().unwrap() =
        vec![(Some(store()), paired.abi_encode().into()), (Some(store()), honest.abi_encode().into())];
    assert_eq!(read(&chain).await, Some(Signed::checkpoint(&honest, Source::Vault)), "the honest provider's is taken");
    // An epoch whose key id the vault has not recorded verifies nothing.
    chain.set_view(VAULT, signerPqAtEpochCall { epoch: 2 }, B256::ZERO.abi_encode());
    assert_eq!(read(&chain).await, None);
}

#[tokio::test]
async fn an_epochs_signer_read_at_a_block_not_yet_final_is_read_again_and_one_read_at_a_final_block_is_kept() {
    let honest = call(&EnclaveKey::test_key());
    let chain = chain(vec![(Some(store()), honest.abi_encode().into())]);
    let (posting, place) = ((10, B256::repeat_byte(7)), Place::Block(B256::repeat_byte(1)));
    let mut signers = Signers::default();
    let read = async |at: &Observed, signers: &mut Signers| {
        posted::checkpoint(&chain, deployment(), posting, place, (at, signers)).await.unwrap().map(|(form, _)| form)
    };
    let (unfinal, last_final) = (observed(100, 0), Observed { finalized: Some(block(100)), ..observed(100, 0) });
    assert!(read(&unfinal, &mut signers).await.is_some());
    // A reorganisation begins epoch 2 with another signer: what was read at a block not yet final is read again.
    chain.set_view(VAULT, signerAtEpochCall { epoch: 2 }, OTHER.abi_encode());
    assert_eq!(read(&unfinal, &mut signers).await, None);
    chain.set_view(VAULT, signerAtEpochCall { epoch: 2 }, Address::from(EnclaveKey::test_key().address()).abi_encode());
    assert!(read(&last_final, &mut signers).await.is_some());
    chain.set_view(VAULT, signerAtEpochCall { epoch: 2 }, OTHER.abi_encode());
    assert!(read(&unfinal, &mut signers).await.is_some(), "read at a final block, the signer is kept");
}

#[tokio::test]
async fn a_watcher_refuses_the_vaults_signers_and_the_operators_admin_key() {
    let signers = BTreeSet::from([AccountId([1; 20]), AccountId([2; 20])]);
    let held = [Address::from([1; 20]), Address::from([2; 20])];
    let chain = Fake::default();
    chain.set_view(VAULT, registryCall {}, Address::ZERO.abi_encode());
    assert_eq!(deployment_keys(&chain, block(100), VAULT, &signers).await.unwrap(), held.to_vec());

    chain.set_view(VAULT, registryCall {}, REGISTRY.abi_encode());
    let operator = Operator {
        candidate: OTHER,
        adminKey: ADMIN,
        adminPqKeyId: B256::repeat_byte(9),
        release: B256::ZERO,
        since: 1,
    };
    chain.set_view(REGISTRY, operatorInEffectCall {}, operator.abi_encode());
    let keys = deployment_keys(&chain, block(100), VAULT, &signers).await.unwrap();
    assert_eq!(keys, [held[0], held[1], ADMIN].to_vec());
}

#[tokio::test(start_paused = true)]
async fn a_posting_no_search_finds_pages_once_a_pass_holds_back_no_proof_and_resolves_once_read() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let chain = chain(Vec::new());
    let mut prover = prover(&scratch_dir("watch-prove-unreadable"));
    let scan = Scan::after(0);
    let posting = ((10, B256::repeat_byte(7)), 2);
    // One poll searches every block back to the vault's first and finds no call.
    assert_eq!(prover.posting(&chain, &chain.now(), &scan, posting).await.unwrap(), None);
    let paged = alerts.try_recv().expect("a search that found nothing pages");
    assert_eq!((paged["alert"].as_str(), paged["epoch"].as_str()), ("watch_proof_failed", "2"));
    for _ in 0..3 {
        assert_eq!(prover.posting(&chain, &chain.now(), &scan, posting).await.unwrap(), None);
    }
    assert!(alerts.try_recv().is_err(), "it pages once a pass, not at every poll");
    assert!(prover.failing.is_empty(), "it holds back no proof of the epoch");
    // The search starts again after its wait, finds the call, and the page resolves.
    let honest = call(&EnclaveKey::test_key());
    *chain.inputs.lock().unwrap() = vec![(Some(store()), honest.abi_encode().into())];
    tokio::time::advance(RETRY_AFTER).await;
    let read = prover.posting(&chain, &chain.now(), &scan, posting).await.unwrap();
    assert_eq!(read, Some(Signed::checkpoint(&honest, Source::Vault)));
    let ended = resolved.try_recv().expect("the page resolves once the form is read");
    assert_eq!((ended["alert_resolved"].as_str(), ended["epoch"].as_str()), ("watch_proof_failed", "2"));
}

#[tokio::test(start_paused = true)]
async fn a_form_a_search_found_is_read_again_from_the_block_its_event_names_once_the_walk_reads_it() {
    let honest = call(&EnclaveKey::test_key());
    let chain = chain(vec![(Some(store()), honest.abi_encode().into())]);
    let mut prover = prover(&scratch_dir("watch-prove-searched"));
    let posting = ((10, B256::repeat_byte(7)), 2);
    let found = prover.posting(&chain, &chain.now(), &Scan::after(0), posting).await.unwrap();
    assert_eq!(found, Some(Signed::checkpoint(&honest, Source::Vault)), "a search finds it");
    // The walk reads its event in a block whose transactions carry no such call, as a reorganisation can leave it.
    *chain.inputs.lock().unwrap() = Vec::new();
    let (root, block_hash) = (B256::repeat_byte(7), B256::repeat_byte(5));
    let event = PostedCheckpoint { seq: 10, root, block: 150, block_hash, log_index: 0 };
    let read = prover.posting(&chain, &chain.now(), &Scan::holding(vec![event]), posting).await.unwrap();
    assert_eq!(read, None, "read again from the event's block, the search's form is not taken");
}

#[tokio::test(start_paused = true)]
async fn a_form_held_that_verified_under_a_pair_its_epoch_no_longer_has_is_let_go() {
    let honest = call(&EnclaveKey::test_key());
    let chain = chain(vec![(Some(store()), honest.abi_encode().into())]);
    // Nothing is final, so epoch 2's pair can still change.
    *chain.lag.lock().unwrap() = None;
    let mut prover = prover(&scratch_dir("watch-prove-stale-pair"));
    let posting = ((10, B256::repeat_byte(7)), 2);
    assert!(prover.posting(&chain, &chain.now(), &Scan::after(0), posting).await.unwrap().is_some());
    prover.evict_stale(&chain, &chain.now()).await;
    assert_eq!(prover.posted.len(), 1, "held while its epoch's pair is the one it verified under");
    // A reorganisation begins epoch 2 with another pair.
    chain.set_view(VAULT, signerAtEpochCall { epoch: 2 }, OTHER.abi_encode());
    prover.evict_stale(&chain, &chain.now()).await;
    assert!(prover.posted.is_empty(), "let go, so the posting under the pair that stands is read");
}

#[tokio::test(start_paused = true)]
async fn an_epochs_pair_is_read_at_the_finalized_block_and_kept_while_the_latest_block_runs_ahead() {
    let honest = call(&EnclaveKey::test_key());
    let chain = chain(vec![(Some(store()), honest.abi_encode().into())]);
    // The finalized block, 95, trails the latest, 100, as it does on a live chain, and epoch 2 has not begun there.
    *chain.lag.lock().unwrap() = Some(5);
    chain.set_view_at(VAULT, signerAtEpochCall { epoch: 2 }, 95, Address::ZERO.abi_encode());
    let mut prover = prover(&scratch_dir("watch-prove-final-pair"));
    let posting = ((10, B256::repeat_byte(7)), 2);
    assert!(prover.posting(&chain, &chain.now(), &Scan::after(0), posting).await.unwrap().is_some());
    let signer_reads = |chain: &Fake| {
        let reads = chain.reads.lock().unwrap();
        reads.iter().filter(|(label, _)| label.starts_with("watch_proof_signer")).map(|(_, at)| *at).collect::<Vec<_>>()
    };
    chain.reads.lock().unwrap().clear();
    prover.evict_stale(&chain, &chain.now()).await;
    assert!(
        signer_reads(&chain).contains(&95) && signer_reads(&chain).contains(&100),
        "the finalized, then the latest"
    );
    assert!(prover.signers.final_pair(2).is_none(), "not begun at the finalized block, it is not kept");
    assert_eq!(prover.posted.len(), 1, "the latest block's pair is the one it verified under");
    // Once the epoch has begun at the finalized block, its pair is read there and kept, and no later poll reads it.
    chain.views_at.lock().unwrap().clear();
    chain.reads.lock().unwrap().clear();
    prover.evict_stale(&chain, &chain.now()).await;
    assert!(signer_reads(&chain).iter().all(|at| *at == 95), "{:?}", signer_reads(&chain));
    assert!(prover.signers.final_pair(2).is_some());
    chain.reads.lock().unwrap().clear();
    prover.evict_stale(&chain, &chain.now()).await;
    assert!(signer_reads(&chain).is_empty(), "kept, it is not read again");
    assert_eq!(prover.posted.len(), 1);
}
