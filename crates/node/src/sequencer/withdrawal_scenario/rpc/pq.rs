//! The vault's ML-DSA-65 keys on the scenario's chain: each key's blob in the store, and the signer pairs the
//! timelock installs.

use alloy::primitives::{Address, B256};
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;

use crate::sequencer::withdrawal_scenario::rpc::{Chain, checkpointSignerPqCall, setSignerCall};
use crate::test_support::pq_stack::{KEY_BLOB_GAS, key_blob_call, key_id};

impl Chain {
    /// Deploys `key`'s blob into the vault's key store, which a stored key leaves as it is, and returns its
    /// PQ key id.
    /// Error cases:
    /// - the deployment reverts
    pub async fn store_key(&self, key: &PqPublicKey) -> anyhow::Result<B256> {
        let receipt =
            self.transact_with_gas(self.deployer, Some(self.pq.key_store), key_blob_call(key), KEY_BLOB_GAS).await?;
        ensure!(receipt.status(), "deploying an ML-DSA key's blob reverted");
        Ok(key_id(key))
    }

    /// Has the timelock install `signer` with `key` as the vault's signer pair in a new epoch, its blob
    /// deployed first.
    /// Error cases:
    /// - the blob's deployment or governance fails, or the vault does not then hold the pair
    pub async fn install_signer(&self, signer: AccountId, key: &PqPublicKey) -> anyhow::Result<()> {
        let signer_pq = self.store_key(key).await?;
        self.govern(setSignerCall { signer: Address::from(signer.0), signerPq: signer_pq }.abi_encode()).await?;
        ensure!(self.read(self.vault, checkpointSignerPqCall {}).await? == signer_pq, "the vault holds another key id");
        Ok(())
    }
}

/// An ML-DSA half's bytes as the vault's calls take them, none for an entry that carries none.
/// Error cases:
/// - the half is not 3,309 bytes in base64
pub(crate) fn pq_bytes(pq: Option<&str>) -> anyhow::Result<Vec<u8>> {
    pq.map(|pq| engine_wire::decode_pq_signature(pq).context("malformed ML-DSA half"))
        .transpose()
        .map(Option::unwrap_or_default)
}
