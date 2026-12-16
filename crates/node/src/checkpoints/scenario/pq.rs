//! The ML-DSA-65 stack a scenario's vault reads, deployed before it with its first signer's key blob.

use alloy::primitives::{Address, B256};
use alloy::rpc::client::RpcClient;
use alloy::rpc::types::TransactionRequest;
use engine_wire::PqPublicKey;

use crate::checkpoints::scenario::transact;
use crate::test_support::pq_stack::{KEY_BLOB_GAS, deploy_pq_stack, key_blob_call, key_id};

/// Deploys the ML-DSA stack from `from`, and `key`'s blob into its store, for a vault whose first signer's
/// ML-DSA key is `key`: the PQ key id and the `PqVerifier` the vault is built with.
pub(crate) async fn deploy_pq(provider: &RpcClient, from: Address, key: &PqPublicKey) -> (B256, Address) {
    let (id, verifier, _) = deploy_pq_with_store(provider, from, key).await;
    (id, verifier)
}

/// `deploy_pq`, with the key store too, into which a scenario deploys more keys (`store_key`).
pub(crate) async fn deploy_pq_with_store(
    provider: &RpcClient,
    from: Address,
    key: &PqPublicKey,
) -> (B256, Address, Address) {
    let stack = deploy_pq_stack(async |code: Vec<u8>| {
        let receipt = transact(provider, TransactionRequest::default().from(from).input(code.into())).await;
        anyhow::ensure!(receipt.status(), "an ML-DSA part's deployment reverted");
        receipt.contract_address.ok_or_else(|| anyhow::anyhow!("the creation receipt names no address"))
    })
    .await
    .expect("the ML-DSA stack deploys");
    store_key(provider, from, stack.key_store, key).await;
    (key_id(key), stack.verifier, stack.key_store)
}

/// Deploys `key`'s blob into `key_store`, which a stored key leaves as it is.
pub(crate) async fn store_key(provider: &RpcClient, from: Address, key_store: Address, key: &PqPublicKey) {
    let input = key_blob_call(key);
    let transaction =
        TransactionRequest::default().from(from).to(key_store).input(input.into()).gas_limit(KEY_BLOB_GAS);
    assert!(transact(provider, transaction).await.status(), "deploying an ML-DSA key's blob reverted");
}
