//! The lifecycle tests' poster: one accepted checkpoint at seq 5, final and latest alike.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alloy::primitives::B256;
use engine_core::Fixed;
use engine_core::types::AccountId;

use super::Chain;
use crate::checkpoints::{AcceptedCheckpoint, LifecycleEvidence, Observation, Poster, VaultState, View, Work};
use crate::log::{Checkpoint, CheckpointDomain};
use crate::tee::EnclaveKey;

pub(super) fn fixture() -> (Poster<Chain>, Work) {
    let key = EnclaveKey::test_key();
    let domain = CheckpointDomain { chain_id: 31337, vault: AccountId([7; 20]) };
    let root = [3; 32];
    let parent = Default::default();
    let checkpoint = Checkpoint {
        seq: 5,
        root: format!("0x{}", hex::encode(root)),
        signer: key.address_hex(),
        signature: key.sign_checkpoint_v2(domain.chain_id, &domain.vault.0, 5, &root, parent).unwrap().ecdsa,
        domain: Some(domain),
        parent: Some(parent),
        pq_signature: None,
        deferred_withdrawals: true,
        v3: None,
    };
    let state = VaultState {
        height: 8,
        signer: AccountId(key.address()),
        checkpoint: Some((5, checkpoint.root.clone())),
        balance: Fixed::from_int(100),
        deposits: 1,
        deposited: Fixed::from_int(100),
        distributions_paid: engine_core::Fixed::ZERO,
    };
    let lifecycle = LifecycleEvidence {
        height: 8,
        block_hash: B256::repeat_byte(8),
        signer: state.signer,
        signer_epoch: 1,
        withdrawals_paused: false,
        total_withdrawn: Fixed::ZERO,
        checkpoint_seq: Some(5),
        checkpoint_root: Some(checkpoint.root.clone()),
        approvals: Vec::new(),
    };
    let at = Observation { view: View::Finalized, state, lifecycle: Some(lifecycle) };
    let chain = Chain {
        latest: Arc::new(Mutex::new(at.clone())),
        finalized: Arc::new(Mutex::new(at)),
        accepted: Arc::new(Mutex::new(BTreeMap::from([(
            5,
            AcceptedCheckpoint {
                seq: 5,
                root: checkpoint.root.clone(),
                signer: AccountId(key.address()),
                signer_epoch: 1,
            },
        )]))),
        claimed: Default::default(),
        pages: Default::default(),
        blocks: Default::default(),
        fail_once: Default::default(),
        deposited_through: Default::default(),
        times: Default::default(),
        time_reads: Default::default(),
        times_fail: Default::default(),
        window_fail: Default::default(),
        exit_checkpoint: Default::default(),
        exit_fail: Default::default(),
        claims_closed: Default::default(),
    };
    let work = Work {
        checkpoint,
        liabilities: Fixed::from_int(100),
        authorized: Fixed::from_int(10),
        deposits: 1,
        distributed: Default::default(),
        coverage: crate::checkpoints::DepositCoverage::Historical,
    };
    (
        Poster {
            chain,
            registry: None,
            domain,
            signer: AccountId(key.address()),
            retry: Duration::from_millis(1),
            pending_deposits_critical_after: Duration::from_secs(1),
            post_withheld: Default::default(),
            episodes: Default::default(),
            relayer_gas: None,
            struck: Default::default(),
        },
        work,
    )
}
