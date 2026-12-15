//! The ML-DSA-65 stack a vault reads, for the local scenarios that deploy one, as the deploy runbook does
//! before the vault: the Keccak-f[1600] helper, the pinned verifier, `PqKeyStore` and `PqVerifier`; and the
//! key blob each enclave needs in the store before the vault checks its signatures.

use std::path::Path;

use alloy::primitives::Address;
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use anyhow::Context;
use engine_wire::PqPublicKey;

/// The gas a key blob's deployment is given: about 19.3M on Anvil, under its 30M block.
pub const KEY_BLOB_GAS: u64 = 21_000_000;

sol! {
    function deploy(bytes pk) external returns (bytes32 keyId);
}

/// The deployed stack: the key store and the `PqVerifier` a vault is built with.
#[derive(Clone, Copy, Debug)]
pub struct PqStack {
    pub key_store: Address,
    pub verifier: Address,
}

/// Deploys the stack through `create`, which sends a contract's creation code and returns its address.
/// Error cases:
/// - an artifact is absent (`forge build` first) or `create` fails
pub async fn deploy_pq_stack(
    mut create: impl AsyncFnMut(Vec<u8>) -> anyhow::Result<Address>,
) -> anyhow::Result<PqStack> {
    let helper = create(helper_creation()?).await?;
    let mldsa = create(creation("ZKNOX_dilithium65.sol/ZKNOX_dilithium65.json", &helper.abi_encode())?).await?;
    let key_store = create(creation("PqKeyStore.sol/PqKeyStore.json", &helper.abi_encode())?).await?;
    let verifier = create(creation("PqVerifier.sol/PqVerifier.json", &(mldsa, key_store).abi_encode_params())?).await?;
    Ok(PqStack { key_store, verifier })
}

/// The key store's call that deploys `key`'s blob, which needs `KEY_BLOB_GAS`.
pub fn key_blob_call(key: &PqPublicKey) -> Vec<u8> {
    deployCall { pk: key.as_bytes().to_vec().into() }.abi_encode()
}

/// `key`'s PQ key id as the vault takes it.
pub fn key_id(key: &PqPublicKey) -> alloy::primitives::B256 {
    key.key_id().into()
}

/// The helper's creation code: its runtime as `contracts/src/pq/f1600/f1600_170.hex` holds it, behind the
/// wrapper that returns it as it is, so its code hash is the one the verifier and the key store bind.
/// Error cases:
/// - the runtime cannot be read or is not hex
fn helper_creation() -> anyhow::Result<Vec<u8>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/src/pq/f1600/f1600_170.hex");
    let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let runtime = hex::decode(text.trim()).context("the helper's runtime is not hex")?;
    let length = u16::try_from(runtime.len()).context("the helper's runtime is over 64 KiB")?;
    let mut code = vec![0x61];
    code.extend_from_slice(&length.to_be_bytes());
    code.extend_from_slice(&[0x80, 0x61, 0x00, 0x0b, 0x5f, 0x39, 0x5f, 0xf3]);
    code.extend_from_slice(&runtime);
    Ok(code)
}

/// `artifact`'s creation code from `contracts/out`, with `args` appended.
/// Error cases:
/// - the artifact is absent or malformed
fn creation(artifact: &str, args: &[u8]) -> anyhow::Result<Vec<u8>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/out").join(artifact);
    let compiled: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&path).with_context(|| format!("forge build first: {}", path.display()))?,
    )?;
    let object = compiled["bytecode"]["object"].as_str().context("creation bytecode")?;
    let mut code = hex::decode(object.trim_start_matches("0x"))?;
    code.extend_from_slice(args);
    Ok(code)
}
