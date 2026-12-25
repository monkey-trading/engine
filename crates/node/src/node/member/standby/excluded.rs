//! A standby key a strike made unpromotable.

use tracing::warn;

use super::Standby;

impl Standby {
    /// Whether the schedule holds this member's standby key but never promotes it, because a struck signer epoch vouched
    /// for it (`standby_key::chain::excluded`). The schedule never registers a key twice, so the member asks no vouch for
    /// it and pages Warning `standby_key_excluded` once, naming the restart that seals a new key. A failed read counts as
    /// not excluded, so the registration goes on as before.
    pub(super) async fn excluded(&mut self) -> bool {
        let key = self.keys.address();
        match crate::standby_key::chain::excluded(&self.chain, &self.domain, self.candidate, key).await {
            Ok(true) => {
                if !std::mem::replace(&mut self.excluded, true) {
                    warn!(
                        alert = "standby_key_excluded",
                        "a struck signer epoch vouched for the standby key {key}, so no promotion installs it and the \
                         schedule takes no new registration of it: restart this member, which seals a new standby key"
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
