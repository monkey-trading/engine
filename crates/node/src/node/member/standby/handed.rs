//! What a node that hands its keys over seals of them before its run ends: the ML-DSA-65 key of the keys it handed
//! over, as the operator key its followers hold (`KeySet::held_operator_key`), by the rule a member's in-process seed
//! follows (`operator_key::seed`). A node that exits once it hands over, as the first holder of keys a `--new-key` start
//! sealed does, keeps nothing in memory for its restart, which then holds no checked identity for the copy's last
//! signer until it follows an operator presenting that key; with this record its restart holds it again
//! (`Standby::restore_held`), so a promotion past the successor confirms that signer with it.

use std::time::Duration;

use alloy::primitives::Address;
use anyhow::Context;
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;
use tracing::{debug, info, warn};

use crate::config::NodeConfig;
use crate::custody::StandbyReader;
use crate::node::KeyStart;
use crate::node::member::Handed;
use crate::node::member::standby::applies;
use crate::standby::HeldKeys;
use crate::standby::operator_key::{sealable, seed_handed};
use crate::standby_key::StandbyKeys;
use crate::standby_key::chain::StandbyChain;

/// How long a read of the vault that a handover's seal, a restart's restore or a promoted start rests on is tried
/// (`retrying`).
const RETRY_FOR: Duration = Duration::from_secs(20);
/// How long it waits after a failed try.
const RETRY_AFTER: Duration = Duration::from_secs(2);

/// Seals with this release's standby keys the ML-DSA-65 key of the keys `handed` gave away, where the liveness rule's
/// standby side applies (`seal_within`); a failure warns, and the run ends as before.
pub(in crate::node) async fn seal_handed(cfg: &NodeConfig, start: &KeyStart, handed: &Handed) {
    let Some(key) = handed.key.clone().filter(|_| applies(cfg)) else { return };
    match opened(cfg, start) {
        Ok((chain, vault, keys)) => drop(seal_within(&chain, vault, &keys, key).await),
        Err(e) => warn!("sealing the ML-DSA key this release handed over failed: {e:#}"),
    }
}

/// Seals in `keys` the ML-DSA-65 key `handed` (`seal_handed_key`), trying again while the chain cannot be read or the
/// seal written (`retrying`). Whether it sealed it.
pub(in crate::node::member) async fn seal_within(
    chain: &impl StandbyChain,
    vault: Address,
    keys: &StandbyKeys,
    handed: (AccountId, PqPublicKey),
) -> bool {
    let signer = handed.0;
    let what = "sealing the ML-DSA key this release handed over";
    match retrying(what, async || seal_handed_key(chain, vault, keys, handed.clone()).await).await {
        Ok(true) => {
            info!(%signer, "sealed the ML-DSA key of the keys this release handed over");
            true
        }
        Ok(false) => {
            debug!(%signer, "the vault's signer is no longer the enclave this release handed over");
            false
        }
        Err(e) => {
            warn!("{e:#}: a restart holds no identity of the key until it follows an operator that presents it");
            false
        }
    }
}

/// Tries `attempt`, named `what`, every `RETRY_AFTER` until it succeeds, for at most `RETRY_FOR`.
/// Error cases:
/// - no try succeeds within `RETRY_FOR`: the error names the last failure
pub(in crate::node::member) async fn retrying<T>(
    what: &str,
    mut attempt: impl AsyncFnMut() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let mut failed = None;
    let trying = async {
        loop {
            match attempt().await {
                Ok(value) => return value,
                Err(e) => {
                    debug!("{what} failed, trying again: {e:#}");
                    failed = Some(e);
                }
            }
            tokio::time::sleep(RETRY_AFTER).await;
        }
    };
    let outcome = tokio::time::timeout(RETRY_FOR, trying).await;
    outcome.map_err(|_| {
        let failed = failed.map_or_else(|| "no try ended".to_owned(), |e| format!("{e:#}"));
        anyhow::anyhow!("{what} did not succeed within {RETRY_FOR:?}: {failed}")
    })
}

/// Seals in `keys` the ML-DSA-65 key `handed` of its enclave, under the vault's signer epoch, while the vault's signer,
/// read through `chain`, is still that enclave (`seed_handed`). Whether it sealed it.
/// Error cases:
/// - the providers have no quorum, or a read fails
/// - the seal cannot be written
pub(in crate::node::member) async fn seal_handed_key(
    chain: &impl StandbyChain,
    vault: Address,
    keys: &StandbyKeys,
    handed: (AccountId, PqPublicKey),
) -> anyhow::Result<bool> {
    let held = HeldKeys::default();
    if !seed_handed(chain, vault, &held, handed).await? {
        return Ok(false);
    }
    let Some(record) = sealable(&held) else { return Ok(false) };
    keys.seal_held_operator_key(record)?;
    Ok(true)
}

/// The custody quorum `cfg` reads the vault's signer through, the vault, and this release's standby keys, opened or
/// sealed now (`StandbyKeys::open_or_seal`).
/// Error cases:
/// - there is no `[log_heads]` or `[tee.sealing]`, the quorum cannot be built, the vault does not parse, or the standby
///   keys cannot be opened or sealed
fn opened(cfg: &NodeConfig, start: &KeyStart) -> anyhow::Result<(StandbyReader, Address, StandbyKeys)> {
    let log_heads = cfg.log_heads.as_ref().context("[log_heads]")?.contract;
    let sealing = cfg.tee.sealing.as_ref().context("a member seals its keys")?;
    let chain = StandbyReader::connect_named(&cfg.custody, log_heads, "handed_key")?;
    let vault = Address::from(cfg.custody.vault.parse::<AccountId>()?.0);
    let sealer = crate::node::keys::sealer(cfg.tee.provider, start)?;
    Ok((chain, vault, StandbyKeys::open_or_seal(&sealing.dir, sealer, cfg.file_sha256)?))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::liveness::fake::{ChainState, FakeChain, VAULT};
    use crate::tee::EnclaveKey;
    use crate::test_support::scratch_dir;

    /// A handover's seal tries again while the chain cannot be read and seals the handed key once it answers, and with
    /// a chain that never answers it seals nothing and gives up at `RETRY_FOR`.
    #[tokio::test(start_paused = true)]
    async fn a_handover_seals_its_key_once_the_chain_answers_and_gives_up_at_its_bound() {
        let key = EnclaveKey::test_key();
        let handed = (AccountId(key.address()), key.pq_public_key().clone());
        let state = ChainState { signer: Address::from(key.address()), epoch: 2, down: true, ..ChainState::default() };
        let chain = Arc::new(FakeChain::new(state));
        let dir = scratch_dir("handed-seal-retries");
        let keys = StandbyKeys::for_test(&dir.join("answered"));
        let answering = chain.clone();
        let answers = tokio::spawn(async move {
            tokio::time::sleep(RETRY_AFTER * 3).await;
            answering.set(|chain| chain.down = false);
        });
        let started = tokio::time::Instant::now();
        assert!(seal_within(chain.as_ref(), VAULT, &keys, handed.clone()).await, "sealed once the chain answers");
        assert!(started.elapsed() >= RETRY_AFTER * 3, "it tried again until then");
        answers.await.unwrap();
        let sealed = keys.held_operator_key().expect("the handed key sealed");
        assert_eq!((sealed.enclave, sealed.epoch, sealed.pq_public_key), (handed.0, 2, handed.1.to_base64()));
        // A chain that never answers.
        chain.set(|chain| chain.down = true);
        let unanswered = StandbyKeys::for_test(&dir.join("unanswered"));
        let started = tokio::time::Instant::now();
        assert!(!seal_within(chain.as_ref(), VAULT, &unanswered, handed).await, "nothing sealed");
        let waited = started.elapsed();
        assert!(waited >= RETRY_FOR && waited < RETRY_FOR + RETRY_AFTER, "it gave up at its bound: {waited:?}");
        assert_eq!(unanswered.held_operator_key(), None);
    }
}
