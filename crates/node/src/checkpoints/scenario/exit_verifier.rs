//! The vault's exit verifier blueprint as the scenarios deploy it, as the deploy runbook does: a contract whose code is
//! the byte 0xfe and then `ExitVerifier`'s creation code, which the vault creates its exit verifier from
//! (`contracts/src/Vault.sol`, `EXIT_VERIFIER_BLUEPRINT_CODEHASH`).

use std::path::Path;

use alloy::primitives::{Address, Bytes, U256, keccak256};
use alloy::rpc::client::RpcClient;
use alloy::rpc::types::TransactionRequest;
use alloy::sol;
use alloy::sol_types::SolCall;
use engine_core::types::AccountId;
use serde_json::Value;

use crate::checkpoints::scenario::transact;

// The vault's and the exit verifier's getters, as `contracts/src/Vault.sol` and `ExitVerifier.sol` declare them.
sol! {
    function checkpointStore() external view returns (address);
    function exitVerifier() external view returns (address);
    function vault() external view returns (address);
}

/// The account the scenarios deploy the blueprint from, impersonated, so no deployer's nonces, by which the scenarios
/// plan the addresses of the contracts it deploys, move with it.
pub(crate) fn blueprint_deployer() -> Address {
    Address::from_word(keccak256("exit verifier blueprint deployer"))
}

/// The initcode that deploys the blueprint: a wrapper returning the code after it, then the byte 0xfe and
/// `ExitVerifier`'s creation code from the compiled contracts.
pub(crate) fn blueprint_initcode() -> Vec<u8> {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/out").join("ExitVerifier.sol/ExitVerifier.json");
    let compiled: Value = serde_json::from_slice(&std::fs::read(path).expect("forge build first")).unwrap();
    let creation = hex::decode(compiled["bytecode"]["object"].as_str().unwrap().trim_start_matches("0x")).unwrap();
    let blueprint = [&[0xfe][..], &creation].concat();
    let length = u16::try_from(blueprint.len()).expect("a blueprint under 64 KiB");
    // PUSH2 length, DUP1, PUSH2 11, PUSH0, CODECOPY, PUSH0, RETURN: returns the 11 wrapper bytes' successors.
    let mut initcode = vec![0x61];
    initcode.extend_from_slice(&length.to_be_bytes());
    initcode.extend_from_slice(&[0x80, 0x61, 0x00, 0x0b, 0x5f, 0x39, 0x5f, 0xf3]);
    initcode.extend_from_slice(&blueprint);
    initcode
}

/// Deploys the exit verifier blueprint from `blueprint_deployer`, and returns its address.
pub(crate) async fn exit_verifier_blueprint(provider: &RpcClient) -> Address {
    let from = blueprint_deployer();
    let ether = format!("{:#x}", U256::from(10u64).pow(U256::from(20u64)));
    let _: Value = provider.request("anvil_setBalance", (from, ether)).await.unwrap();
    let _: Value = provider.request("anvil_impersonateAccount", (from,)).await.unwrap();
    let request = TransactionRequest::default().from(from).input(blueprint_initcode().into());
    let receipt = transact(provider, request).await;
    assert!(receipt.status(), "the exit verifier blueprint's deployment reverted");
    receipt.contract_address.unwrap()
}

/// Asserts that the vault at `vault` sits where the node and the exit read it from: its exit verifier at its CREATE
/// nonce 1, naming it, and its store at nonce 2, where `checkpoints::store::address` finds it.
pub(crate) async fn assert_placed(provider: &RpcClient, vault: Address) {
    let verifier: Address = call(provider, vault, exitVerifierCall {}).await;
    assert_eq!(verifier, vault.create(1), "the exit verifier at nonce 1");
    assert_eq!(call(provider, verifier, vaultCall {}).await, vault, "the exit verifier names the vault");
    let store: Address = call(provider, vault, checkpointStoreCall {}).await;
    assert_eq!(store, crate::checkpoints::store::address(AccountId(vault.into())), "the store at nonce 2");
}

/// The view call `call` to `to` at the latest block.
async fn call<C: SolCall>(provider: &RpcClient, to: Address, call: C) -> C::Return {
    let request = TransactionRequest::default().to(to).input(call.abi_encode().into());
    let out: Bytes = provider.request("eth_call", (request, "latest")).await.unwrap();
    C::abi_decode_returns(&out).unwrap()
}
