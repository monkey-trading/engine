//! A standby key a strike made unpromotable.

use tracing::warn;

use super::Standby;

impl Standby {
    /// Returns whether the schedule holds this member's standby key but never promotes it
    /// (`standby_key::chain::excluded`). The schedule excludes a key for one of three reasons:
    /// - the key has no root vouch, and a strike marked the epoch of every vouch that it holds;
    /// - the key's vouch chain holds the signing key of a struck epoch;
    /// - the key was once the vault's signer.
    ///
    /// The schedule never registers a key twice, so the member asks for no vouch for it. It pages Warning
    /// `standby_key_excluded` once, naming the restart that seals a new key. A failed read counts as not excluded, so
    /// the registration goes on as before.
    pub(super) async fn excluded(&mut self) -> bool {
        let key = self.keys.address();
        match crate::standby_key::chain::excluded(&self.chain, &self.domain, self.candidate, key).await {
            Ok(true) => {
                if !std::mem::replace(&mut self.excluded, true) {
                    warn!(
                        alert = "standby_key_excluded",
                        "no promotion installs the standby key {key}. One of three causes holds. It has no root vouch \
                         and a strike marked the epoch of every vouch it holds. Its vouch chain holds the signing key \
                         of a struck epoch. It was once the vault's signer. The schedule accepts no new registration \
                         of it. Restart this member, which seals a new standby key"
                    );
                }
                true
            }
            Ok(false) => false,
            Err(e) => {
                warn!("reading whether a strike excluded the standby key failed: {e:#}");
                false
            }
        }
    }
}
