//! The operator key a member's followers hold, beside its standby keys: what it seals of that key for a restart, what
//! a restart holds again, the key it handed over, and the vault's record of a signer epoch's pair, which confirms the
//! outgoing signer's key at a promotion when the member holds none (`promoted::outgoing::confirm_outgoing`).

use alloy::primitives::B256;
use engine_core::types::AccountId;
use futures_util::future::BoxFuture;
use tracing::warn;

use crate::node::member::standby::Standby;
use crate::node::member::standby::handed::retrying;
use crate::standby_key::chain::StandbyChain;

impl Standby {
    /// Seals the operator key a follower of this member checked, `held`, with the standby keys once it changes, for a
    /// restart to hold again (`restore_held`); a write that fails warns, and the next turn of the loop tries again.
    pub(in crate::node::member) fn seal_held(&self, held: &crate::standby::HeldKeys) {
        let Some(checked) = crate::standby::operator_key::sealable(held) else { return };
        if let Err(e) = self.keys.seal_held_operator_key(checked) {
            warn!("sealing the operator key a follower of this member checked failed: {e:#}");
        }
    }

    /// Holds again in `held`, while it holds nothing, the operator key a follower of this member checked and the standby
    /// keys sealed before a restart, unless the vault's signer epoch at the latest block the custody quorum agrees on
    /// has moved past it but to the epoch this member's own promotion opened, whose signer is its standby key
    /// (`operator_key::restore`). The read is tried again for a bound (`retrying`). Whether it did.
    /// Error cases:
    /// - the signer or the epoch cannot be read within the bound, or the sealed key does not decode
    pub(in crate::node::member) async fn restore_held(&self, held: &crate::standby::HeldKeys) -> anyhow::Result<bool> {
        let Some(sealed) = self.keys.held_operator_key() else { return Ok(false) };
        restore_sealed((&self.chain, self.domain.vault), held, &sealed, self.address()).await
    }

    /// Holds in `held` the ML-DSA-65 key this member handed over with the signer's keys, `handed`, under the vault's
    /// signer and signer epoch at the latest block the custody quorum agrees on (`operator_key::seed`). Whether it did.
    /// Error cases:
    /// - the signer or the epoch cannot be read
    pub(in crate::node::member) async fn seed_handed(
        &self,
        held: &crate::standby::HeldKeys,
        handed: (AccountId, engine_wire::PqPublicKey),
    ) -> anyhow::Result<bool> {
        crate::standby::operator_key::seed_handed(&self.chain, self.domain.vault, held, handed).await
    }

    /// Signer epoch `epoch`'s pair as the vault records it at the latest block the custody quorum agrees on: its address
    /// and its ML-DSA-65 key's PQ key id, the read tried again for a bound (`retrying`).
    /// Error cases:
    /// - the pair cannot be read within the bound
    pub(in crate::node::member) async fn signer_pair_at(&self, epoch: u64) -> anyhow::Result<(AccountId, B256)> {
        let read = async || {
            let read: BoxFuture<'_, anyhow::Result<(alloy::primitives::Address, B256)>> = Box::pin(async {
                let block = self.chain.latest().await?;
                crate::log_heads::pq::pair_at(&block, self.domain.vault, epoch).await
            });
            read.await
        };
        let (signer, id) = retrying(&format!("reading signer epoch {epoch}'s pair from the vault"), read).await?;
        Ok((AccountId(signer.0.0), id))
    }
}

/// Holds `sealed` again in `held` under the vault's signer and signer epoch, read through `chain` at its latest agreed
/// block and tried again for a bound (`retrying`), `own` being this member's standby key (`operator_key::restore`).
/// Whether it did.
/// Error cases:
/// - the signer or the epoch cannot be read within the bound, or the sealed key does not decode
async fn restore_sealed(
    (chain, vault): (&impl StandbyChain, alloy::primitives::Address),
    held: &crate::standby::HeldKeys,
    sealed: &crate::tee::keys::SealedOperatorKey,
    own: AccountId,
) -> anyhow::Result<bool> {
    let what = "reading the vault's signer to restore the sealed operator key";
    let (signer, epoch) =
        retrying(what, async || crate::standby::operator_key::signer_and_epoch(chain, vault).await).await?;
    crate::standby::operator_key::restore(held, sealed, epoch, signer == own)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::liveness::fake::{ChainState, FakeChain, VAULT};
    use crate::standby::HeldKeys;
    use crate::standby::operator_key::held_key;
    use crate::tee::EnclaveKey;
    use crate::tee::keys::SealedOperatorKey;

    /// A restart's restore of the sealed operator key tries the vault's signer again while the chain cannot be read,
    /// holds the key once it answers, and with a chain that never answers holds nothing and fails at its bound.
    #[tokio::test(start_paused = true)]
    async fn a_restore_tries_the_vault_again_until_it_answers_and_fails_at_its_bound() {
        let key = EnclaveKey::test_key();
        let enclave = AccountId(key.address());
        let sealed = SealedOperatorKey { enclave, epoch: 2, pq_public_key: key.pq_public_key().to_base64() };
        let state = ChainState {
            signer: alloy::primitives::Address::from(key.address()),
            epoch: 2,
            down: true,
            ..ChainState::default()
        };
        let chain = Arc::new(FakeChain::new(state));
        let answering = chain.clone();
        let answers = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            answering.set(|chain| chain.down = false);
        });
        let (held, own) = (HeldKeys::default(), AccountId([0x5b; 20]));
        assert!(restore_sealed((chain.as_ref(), VAULT), &held, &sealed, own).await.unwrap(), "held once it answers");
        answers.await.unwrap();
        assert_eq!(held_key(&held, enclave), Some(key.pq_public_key().clone()));
        chain.set(|chain| chain.down = true);
        let (unanswered, started) = (HeldKeys::default(), tokio::time::Instant::now());
        let failed = restore_sealed((chain.as_ref(), VAULT), &unanswered, &sealed, own).await.unwrap_err();
        assert!(failed.to_string().contains("did not succeed within"), "{failed:#}");
        assert!(started.elapsed() >= std::time::Duration::from_secs(20), "{:?}", started.elapsed());
        assert_eq!(held_key(&unanswered, enclave), None);
    }
}
