//! The fixture's v3 fields and their signing.

use crate::checkpoints::rpc::submission::tests::domain;
use crate::checkpoints::rpc::submission::tests::fakes;
use crate::log::CheckpointParent;
use crate::tee::EnclaveKey;

/// What the fixture's checkpoints commit to beyond v2's fields: stamped at the fake chain's time, in its first epoch.
pub(in crate::checkpoints::rpc::submission) fn v3() -> crate::log::CheckpointV3 {
    crate::log::CheckpointV3 {
        prefix: engine_core::eip712::B256::from([0x0a; 32]),
        stamp: fakes::CHAIN_TIME * 1000,
        inputs: engine_core::eip712::B256::ZERO,
        epoch: 1,
        assignment: Default::default(),
        seal_link: engine_core::eip712::B256::from([0x0b; 32]),
        points: engine_core::eip712::B256::from([0x0c; 32]),
    }
}

/// `key`'s two halves over the v3 checkpoint at `seq` with `root` over `parent`, its v3 fields `v3()`'s.
pub(in crate::checkpoints::rpc::submission) fn sign_v3(
    key: &EnclaveKey,
    seq: u64,
    root: &[u8; 32],
    parent: CheckpointParent,
) -> anyhow::Result<crate::tee::HybridSignature> {
    key.sign_checkpoint_v3(domain(), seq, root, parent, &v3())
}
