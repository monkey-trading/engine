//! `engine admin sign-admission`: the admission of a successor enclave's standby key and its ML-DSA-65 key's
//! id, for its release, signed by the key that answers for it (`handover::admission`), written to the file its
//! node reads.
//! The key signs as itself; the release that holds the keys decides whether it answers for the
//! successor.

use std::path::PathBuf;

use anyhow::{Context, ensure};
use clap::Args;
use engine_core::types::AccountId;

use crate::admin::AdminSigner;
use crate::config::NodeConfig;
use crate::handover::admission::Admission;
use crate::log::CheckpointDomain;

#[derive(Args)]
pub struct SignArgs {
    /// The successor's release, the keccak of its launch measurement and config hash, in hex, as the
    /// vault or the registry names it.
    #[arg(long)]
    release: String,
    /// The successor enclave's standby key, in hex, as its node logs it.
    #[arg(long)]
    key: String,
    /// The id of the standby key's ML-DSA-65 key, the keccak-256 of its public key, in hex, as its node logs it
    /// (`pq_key_id`).
    #[arg(long)]
    pq_key_id: String,
    /// Where to write the admission: `handover-admission.json` in the successor's sealing directory.
    #[arg(long)]
    out: PathBuf,
}

/// Signs the admission `args` names with `signer`, both halves of a signer with an ML-DSA-65 key, for `cfg`'s
/// custody chain and vault, and writes it to `args.out`.
/// Error cases:
/// - the config's vault is not an address, the release or the ML-DSA-65 key's id is not 32 bytes of hex, or the
///   key not an address
/// - the signer cannot sign, or the file cannot be written
pub(super) async fn sign(cfg: &NodeConfig, signer: &AdminSigner, args: &SignArgs) -> anyhow::Result<()> {
    let domain = CheckpointDomain { chain_id: cfg.custody.chain_id, vault: cfg.custody.vault.parse()? };
    let release = bytes32(&args.release, "--release", "a release's keccak")?;
    let pq_key_id = bytes32(&args.pq_key_id, "--pq-key-id", "an ML-DSA-65 key's keccak")?;
    let standby: AccountId = args.key.parse().map_err(|e| anyhow::anyhow!("--key is not an address: {e}"))?;
    let admission = Admission::sign_with(signer, domain, (standby, pq_key_id), release).await?;
    let json = serde_json::to_string_pretty(&admission).context("encoding the admission")?;
    std::fs::write(&args.out, format!("{json}\n")).with_context(|| format!("writing {}", args.out.display()))?;
    let by = signer.pq_key_id().map_or_else(String::new, |id| format!(" and ML-DSA-65 key {id}"));
    println!(
        "{}{by} admitted standby key {standby} with ML-DSA-65 key 0x{} for release 0x{}, in {}",
        signer.address(),
        hex::encode(pq_key_id),
        hex::encode(release),
        args.out.display()
    );
    Ok(())
}

/// The 32 bytes `text` holds in hex, `0x` or not, named `flag` and `what` in a refusal.
/// Error cases:
/// - `text` is not hex of 32 bytes
fn bytes32(text: &str, flag: &str, what: &str) -> anyhow::Result<[u8; 32]> {
    let bytes = hex::decode(text.trim_start_matches("0x")).with_context(|| format!("{flag} is not hex"))?;
    ensure!(bytes.len() == 32, "{flag} is {} bytes, not the 32 of {what}", bytes.len());
    Ok(bytes.try_into().expect("checked to be 32 bytes"))
}

#[cfg(test)]
mod tests;
