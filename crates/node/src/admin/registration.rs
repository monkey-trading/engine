//! `engine admin sign-registration`: both halves of an admin key pair's authorization of a candidate's
//! registration in the operator registry (`contracts/src/RegistrationCheck.sol`). The EIP-712 digest names the
//! candidate, the key's address, its ML-DSA-65 key's id and the key's next authorization nonce, under the registry's
//! domain, version 2, on the custody chain; the ECDSA half signs it from a key file or a Ledger, and the ML-DSA-65
//! half from its passphrase-encrypted file. It prints what `register` takes.

use alloy::primitives::{Address, B256, U256};
use alloy::sol;
use alloy::sol_types::{SolStruct, eip712_domain};
use anyhow::Context;
use clap::Args;

use crate::admin::AdminSigner;
use crate::config::NodeConfig;

sol! {
    /// The type both halves of an admin key pair sign to authorize its registration by a candidate.
    struct RegistrationAuthorization {
        address candidate;
        address adminKey;
        bytes32 adminPqKeyId;
        uint256 nonce;
    }
}

#[derive(Args)]
pub struct RegistrationArgs {
    /// The candidate the key authorizes: the address that sends `register`.
    #[arg(long)]
    candidate: String,
    /// The key's next authorization nonce: the registry's `authorizationNonce(<admin key address>)`.
    #[arg(long)]
    nonce: u64,
}

/// The EIP-712 domain separator and struct hash of the authorization of `candidate`'s registration of the admin key
/// pair `admin_key` and `admin_pq_key_id` at `nonce`, for the registry `registry` on chain `chain_id`: the digest
/// `RegistrationCheck.registrationDigest` gives.
pub(crate) fn registration_typed_hashes(
    chain_id: u64,
    registry: Address,
    candidate: Address,
    (admin_key, admin_pq_key_id): (Address, B256),
    nonce: u64,
) -> (B256, B256) {
    let domain = eip712_domain! {
        name: "EngineOperatorRegistry",
        version: "2",
        chain_id: chain_id,
        verifying_contract: registry,
    };
    let typed = RegistrationAuthorization {
        candidate,
        adminKey: admin_key,
        adminPqKeyId: admin_pq_key_id,
        nonce: U256::from(nonce),
    };
    (domain.separator(), typed.eip712_hash_struct())
}

/// Signs the authorization `args` names with `signer`, which must hold an ML-DSA-65 key, for `cfg`'s custody chain and
/// operator registry, and prints the digest, the pair, the public key and both signatures.
/// Error cases:
/// - see `sign_for`
pub(super) async fn sign(cfg: &NodeConfig, signer: &AdminSigner, args: &RegistrationArgs) -> anyhow::Result<()> {
    let registry =
        cfg.custody.evm.as_ref().and_then(|evm| evm.staking.as_ref()).map(|staking| staking.registry.contract);
    sign_for(cfg.custody.chain_id, registry, signer, args).await
}

/// `sign` for the registry `registry` on chain `chain_id`.
/// Error cases:
/// - no registry is named, or the candidate is not an address
/// - the signer holds no ML-DSA-65 key, or cannot sign (see `AdminSigner::sign_typed`)
async fn sign_for(
    chain_id: u64,
    registry: Option<Address>,
    signer: &AdminSigner,
    args: &RegistrationArgs,
) -> anyhow::Result<()> {
    let registry = registry.context("the config names no operator registry ([custody.evm.staking.registry])")?;
    let candidate: Address =
        args.candidate.parse().map_err(|e| anyhow::anyhow!("--candidate is not an address: {e}"))?;
    let public_key =
        signer.pq_public_key().context("a registration needs the admin key's ML-DSA-65 half (--pq-key-file)")?.clone();
    let admin_key = Address::from(signer.address().0);
    let pair = (admin_key, public_key.key_id());
    let (separator, struct_hash) = registration_typed_hashes(chain_id, registry, candidate, pair, args.nonce);
    let signed = signer.sign_typed(separator, struct_hash).await?;
    let pq = signed.pq.context("the signer gave no ML-DSA-65 half")?;
    println!("registration digest: {}", crate::admin::ledger::typed_digest(separator, struct_hash));
    println!("admin key: {admin_key}");
    println!("admin ML-DSA-65 key id: {}", pair.1);
    println!("adminPqKey: 0x{}", hex::encode(public_key.as_bytes()));
    println!("signature: 0x{}", hex::encode(signed.ecdsa));
    println!("pqSignature: 0x{}", hex::encode(pq.signature.as_bytes()));
    Ok(())
}

#[cfg(test)]
mod tests;
