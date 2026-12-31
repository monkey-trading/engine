//! Where a follower takes the followed operator's ML-DSA key, and its read within a stint's bounds.

use std::time::Duration;

use anyhow::Context;

use crate::standby::deployment::Deployed;
use crate::standby::operator::Followed;
use crate::standby::operator_key::OperatorKeys;
use crate::standby::replica::Follower;

impl Follower {
    /// This follower, taking the followed operator's ML-DSA key from `keys`.
    pub(crate) fn with_operator_keys(self, keys: OperatorKeys) -> Self {
        Self { keys: Some(keys), ..self }
    }

    /// Takes the followed operator's ML-DSA key from `keys` from the next stint on. A watcher calls it when the
    /// vault moves to another signer epoch, whose key has another id.
    pub(crate) fn set_operator_keys(&mut self, keys: OperatorKeys) {
        self.keys = Some(keys);
    }

    /// Returns the id that the follower's key source takes the operator's key by, when the source is `named`.
    #[cfg(test)]
    pub(crate) fn operator_key_id(&self) -> Option<engine_core::eip712::B256> {
        self.keys.as_ref().and_then(OperatorKeys::named_id)
    }

    /// The identity `followed`'s frames must be signed by (see `OperatorKeys::signer`), read within
    /// `budget` and before `until`, if any, turns true, as a stint connects.
    /// Error cases:
    /// - the follower was given no key source, or the source takes no key
    /// - the read takes longer than `budget`, or `until` ends it
    pub(super) async fn signer(
        &mut self,
        cfg: &impl Deployed,
        followed: &Followed,
        (budget, until): (Duration, Option<tokio::sync::watch::Receiver<bool>>),
    ) -> anyhow::Result<engine_wire::Signer> {
        let keys = self.keys.as_mut().context("the follower has no source for the operator's ML-DSA key")?;
        let read = tokio::time::timeout(budget, keys.signer(cfg, followed));
        let ended = async {
            match until {
                Some(mut until) => _ = until.wait_for(|ended| *ended).await,
                None => std::future::pending().await,
            }
        };
        let read = tokio::select! {
            read = read => read.context("reading the operator's ML-DSA key took the stint's budget")?,
            () = ended => {
                anyhow::bail!("following ended before {} connected and its ML-DSA key was read", followed.origin)
            }
        };
        read.context("the operator's ML-DSA key")
    }
}
