//! Signs a digest's ML-DSA-65 half as the published mock enclave signs it, for a scenario that posts that enclave's log
//! heads (`scripts/dev-log-heads.sh`) or a checkpoint (`scripts/dev-watch.sh`) by hand: hedged, over
//! `engine.hybrid.v1 ‖ <digest>`, under the development identity's published seed, 32 bytes of 0x43
//! (`config/test-keys.toml`), printed as `0x` hex.
//!
//! ```text
//! cargo run -p engine-node --example mock_pq_sign -- <digest: 0x and 64 hex digits>
//! ```

use anyhow::{Context, anyhow, bail};
use aws_lc_rs::signature::{ML_DSA_65_SIGNING, PqdsaKeyPair};

/// The published mock enclave's ML-DSA-65 seed.
const MOCK_SEED: [u8; 32] = [0x43; 32];

/// Reads the digest, signs it and prints the signature.
/// Error cases:
/// - the arguments are not one `0x` hex digest of 32 bytes
/// - AWS-LC fails to derive the key or to sign
fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(digest), None) = (args.next(), args.next()) else { bail!("usage: mock_pq_sign <digest>") };
    let digest: [u8; 32] = hex::decode(digest.strip_prefix("0x").context("the digest is 0x hex")?)
        .context("the digest is 0x hex")?
        .try_into()
        .map_err(|_| anyhow!("the digest is not 32 bytes"))?;
    let key = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &MOCK_SEED)
        .map_err(|e| anyhow!("the ML-DSA-65 key does not derive from its seed: {e}"))?;
    let mut signature = vec![0; ML_DSA_65_SIGNING.signature_len()];
    let len = key
        .sign(&engine_wire::pq_message(&digest), &mut signature)
        .map_err(|e| anyhow!("ML-DSA-65 signing failed: {e}"))?;
    println!("0x{}", hex::encode(&signature[..len]));
    Ok(())
}
