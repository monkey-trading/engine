//! The `operator_quote_unverified` episode of an origin a member follows under its held key while it checks that
//! origin's quote in the background (`Attested::take`). The check pages when it fails, and the episode ends when a check
//! takes the held key at that origin, when the member follows another origin, or when it stops following, as for its own
//! turn; a check still running then is aborted. The page and its end are both logged under the keys' lock, by the check
//! only while the member still waits for it, so a check whose origin the member left pages nothing after the episode
//! ended.

use anyhow::ensure;
use engine_wire::PqPublicKey;
use futures_util::future::BoxFuture;
use tracing::{info, warn};

use crate::standby::operator_key::{Held, HeldKeys, Keys};

impl Keys {
    /// Aborts the background check of, and ends the episode of, every origin but `following`, the one the member
    /// follows next, or of every origin when it follows none.
    pub(super) fn leave(&mut self, following: Option<&str>) {
        let left = |origin: &String| following != Some(origin.as_str());
        if let Some((_, task)) = self.recheck.take_if(|(origin, _)| left(origin)) {
            task.abort();
        }
        if let Some(origin) = self.unverified.take_if(|origin| left(origin)) {
            info!(
                alert_resolved = "operator_quote_unverified",
                origin, "the operator left this origin, so its quote is no longer followed"
            );
        }
    }

    /// Holds `held`, which a full check took at its origin: the background check of the key held before is aborted,
    /// and that origin's episode ends.
    pub(super) fn took(&mut self, held: Held) {
        if let Some((_, task)) = self.recheck.take() {
            task.abort();
        }
        let origin = held.origin.clone();
        self.held = Some(held);
        self.checked(&origin);
    }

    /// Ends the episode of `origin`, whose quote a check took the held key from.
    fn checked(&mut self, origin: &str) {
        if let Some(origin) = self.unverified.take_if(|open| open == origin) {
            info!(alert_resolved = "operator_quote_unverified", origin, "the operator's quote at its origin checks");
        }
    }
}

/// Stops the following `keys` serves: every origin's background check is aborted and its episode ends, as when the
/// member takes its own turn.
pub(crate) fn stop_following(keys: &HeldKeys) {
    keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner).leave(None);
}

/// `check`, the background check of `origin`'s quote, which must take `key`, its outcome taken into `keys` while it is
/// still the check they wait for (`Keys::recheck`): one that takes the key makes `origin` the held key's, which later
/// stints then follow with no fetch, and ends its episode; one that does not pages Warning `operator_quote_unverified`,
/// whose episode stays open.
pub(super) async fn rechecked(
    keys: HeldKeys,
    origin: String,
    key: PqPublicKey,
    check: BoxFuture<'static, anyhow::Result<PqPublicKey>>,
) {
    let checked = check.await.and_then(|taken| {
        ensure!(taken == key, "it binds another ML-DSA key than the one its signer epoch proved");
        Ok(taken)
    });
    let mut keys = keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // A check the member stopped waiting for, as after it left the origin, takes nothing and pages nothing.
    if !keys.recheck.as_ref().is_some_and(|(_, task)| task.id() == tokio::task::id()) {
        return;
    }
    keys.recheck = None;
    match checked {
        Ok(_) => {
            if let Some(held) = keys.held.as_mut().filter(|held| held.key == key) {
                held.origin = origin.clone();
            }
            keys.checked(&origin);
        }
        Err(e) => {
            warn!(
                alert = "operator_quote_unverified",
                origin,
                "following the operator under the ML-DSA key its signer epoch proved, but its quote at this origin \
                 does not check: {e:#}"
            );
            keys.unverified = Some(origin);
        }
    }
}
