//! The operator faults scenario's heads: read and signed as the enclave's log-head poster reads and signs them, and
//! forged as a holder of the ECDSA key alone would sign them.

use std::path::Path;
use std::sync::Arc;

use alloy::primitives::{Address, B256, Bytes, U256, keccak256};
use engine_core::types::{AccountId, Millis};

use super::super::chain::Chain;
use super::{Evidence, ProvenHead};
use crate::config::NodeConfig;
use crate::liveness::Released;
use crate::liveness::operator::Signing;
use crate::log::CheckpointDomain;
use crate::log_heads::v2::{Assignment, Inputs, next};
use crate::log_heads::{HeadV2, HeadsChain, HeadsRpc, Hold};
use crate::seed_relay::schedule::next_boundary;
use crate::tee::EnclaveKey;

/// The custody quorum's reads of the turn naming the operator, as the log-head poster makes them.
pub(super) fn heads_rpc(chain: &Chain, log_heads: Address, dir: &Path) -> HeadsRpc {
    std::fs::create_dir_all(dir).unwrap();
    let anvil = std::fs::read_to_string(crate::test_support::ANVIL_CONFIG).unwrap();
    let mut cfg: NodeConfig = toml::from_str(&format!(
        "{anvil}\n[checkpoints]\nrpc_url = \"{}\"\nrelayer = \"{:#x}\"\nretry_interval = \"1s\"\nrpc_timeout = \"5s\"\n\n\
         [log_heads]\ncontract = \"{log_heads:#x}\"\nrelayer = \"{:#x}\"\ninterval = \"1h\"\n",
        chain.url, chain.accounts[8], chain.accounts[5]
    ))
    .unwrap();
    cfg.custody = super::super::node::custody_section(chain, dir, cfg.custody);
    cfg.custody.vault = format!("{:#x}", chain.vault);
    let domain = CheckpointDomain { chain_id: cfg.custody.chain_id, vault: AccountId(chain.vault.into()) };
    let quorum = Arc::new(crate::custody::heads_reader(&cfg.custody).unwrap());
    HeadsRpc::new(cfg.checkpoints.as_ref().unwrap(), cfg.log_heads.as_ref().unwrap(), domain, dir, quorum).unwrap()
}

/// The v2 head the enclave signs for `released`, built and signed as its log-head poster builds and
/// signs one: the turn naming the operator read from the chain, the assignment bound when `keys`, the
/// release and generation the enclave's keys are sealed in, are that turn's, the head from both, and
/// its digest under `epoch` of `vault` signed by `key`.
pub(super) async fn enclave_head(
    heads: &HeadsRpc,
    keys: (B256, u64),
    released: Released,
    reached: Millis,
    (key, vault, epoch): (&EnclaveKey, Address, u64),
) -> Signed {
    // As the poster does: the signer epoch's posted head, the parent a head extends (none here),
    // then the turn read at the block it was agreed at.
    let (posted_epoch, parent) = heads.posted().await.unwrap();
    assert_eq!(posted_epoch, epoch);
    let turn = heads.turn().await.unwrap().expect("a turn names the operator");
    let bound = Assignment::held(&turn, Some(keys));
    // The permission is good until the next turn boundary after the read's time, as the liveness rule
    // gives it, `reached` standing for the read's time.
    let until = next_boundary(u64::try_from(reached).unwrap() / 1000).saturating_mul(1000);
    let inputs = Inputs {
        signing: Signing::Tip(Some((epoch, turn.set)), until),
        tip: released,
        hold: Hold::Live,
        parent,
        reached: Some(reached),
        last_signed: 0,
        epoch,
    };
    let head = next(&turn, bound, Some(keys), inputs).expect("a head to sign");
    signed(head, key, vault, epoch)
}

/// A head with both halves of its signature: ECDSA, and ML-DSA-65, each as `LogHeads` and `prove` take it.
pub(super) type Signed = (HeadV2, Bytes, Bytes);

/// `head` signed by `key` with both halves under `epoch` of `vault`, as the enclave's poster signs it.
pub(super) fn signed(head: HeadV2, key: &EnclaveKey, vault: Address, epoch: u64) -> Signed {
    let signature = key.sign_log_head(head.digest(31337, vault, epoch)).unwrap();
    let pq = crate::log_heads::pq_bytes(&signature.pq).unwrap();
    (head, signature.ecdsa.parse().unwrap(), pq.into())
}

/// A signed head as `prove` takes it, naming the assignment's revision at `revision`.
pub(super) fn evidence((head, signature, pq): &Signed, revision: u64) -> Evidence {
    Evidence { head: abi(head), signature: signature.clone(), pqSignature: pq.clone(), revision: U256::from(revision) }
}

/// `head` as `prove` takes it.
pub(super) fn abi(head: &HeadV2) -> ProvenHead {
    let (parent_seq, parent_link) = head.parent.map_or((0, B256::ZERO), |parent| (parent.seq, parent.link));
    ProvenHead {
        seq: head.head.seq,
        link: head.head.link,
        parentSeq: parent_seq,
        parentLink: parent_link,
        turn: head.turn,
        position: head.position,
        release: head.release,
        generation: head.generation,
        stamp: head.stamp,
        signedAt: head.signed_at,
        hold: head.hold.code(),
        confirmer: head.confirmer,
        blockNumber: head.block_number,
        blockHash: head.block_hash,
    }
}

/// `head` with `pq`, another head's ML-DSA half, and an ECDSA half `key` signs over `head`'s digest under `epoch` of
/// `vault` bound to `pq`, as a forger of the ECDSA key alone would sign it.
pub(super) fn forged(head: &HeadV2, pq: &Bytes, (key, vault, epoch): (&EnclaveKey, Address, u64)) -> Signed {
    let bound = crate::log_heads::hybrid_head_digest(head.digest(31337, vault, epoch), keccak256(pq).0);
    (*head, key.sign_digest(bound).parse().unwrap(), pq.clone())
}
