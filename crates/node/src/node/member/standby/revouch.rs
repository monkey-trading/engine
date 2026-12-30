//! Keeping the standby key vouched for under the signer epoch in force. A strike leaves a key promotable while it keeps
//! a root vouch or a vouch of an epoch no strike marked (`StandbyCheck.excluded`). So once the vault's signer moves to
//! a new epoch, the member asks that signer to vouch for its key again and sends the vouch to the schedule's check
//! (`addVouch`) from its liveness caller's account. The key keeps its earlier vouches too. Each member also watches the
//! set in effect, and raises Warning `standby_keys_single_epoch` while no promotable key in it rests on anything but
//! the epoch in force: a strike of that epoch would then leave no one to promote.

use std::time::{Duration, Instant};

use alloy::primitives::Address;
use engine_core::types::Millis;
use futures_util::future::BoxFuture;
use tracing::{info, warn};

use crate::handover::evidence::Quoting;
use crate::liveness::caller::Sending;
use crate::node::member::standby::Standby;
use crate::standby::Followed;
use crate::standby_key::chain::StandbyChain;
use crate::standby_key::chain::vouches::{Due, add_vouch_calldata, rest_beyond_epoch, revouch_due};
use crate::standby_key::vouch::request;
use crate::tee::Attestor;

/// How long after a vouch is sent the member asks again for one, while the key still keeps none of the epoch in force.
const RESEND_AFTER: Duration = Duration::from_secs(10 * 60);

/// The `standby_keys_single_epoch` episode.
#[derive(Debug, Default)]
pub(super) struct SingleEpoch {
    open: bool,
}

impl SingleEpoch {
    /// Takes a read of the set in effect: `beyond` of its `keys` promotable standby keys rest on something besides
    /// signer epoch `epoch`. Raises the alert when none does, once an episode, and resolves it once one does.
    pub(super) fn note(&mut self, epoch: u64, keys: usize, beyond: usize) {
        if beyond > 0 {
            if std::mem::take(&mut self.open) {
                info!(
                    alert_resolved = "standby_keys_single_epoch",
                    "{beyond} of the set's {keys} promotable standby keys rest on more than signer epoch {epoch}"
                );
            }
        } else if !std::mem::replace(&mut self.open, true) {
            warn!(
                alert = "standby_keys_single_epoch",
                "none of the set's {keys} promotable standby keys rests on a root vouch or on another epoch than signer \
                 epoch {epoch}: a strike of that epoch would leave no member to promote until the timelock installs a \
                 signer"
            );
        }
    }
}

impl Standby {
    /// Sends a vouch of the promotable standby key by the vault's signer when the key keeps none of the signer epoch in
    /// force: asked for as a registration's is (`vouched`), and taken only from the signer. At most one a
    /// `RESEND_AFTER` for each epoch.
    /// Error cases:
    /// - none: a failed read, vouch or send is tried again at a later call
    pub(super) async fn revouch(
        &mut self,
        quoting: &Quoting<'_>,
        attestor: &dyn Attestor,
        reached: Millis,
        operator: Option<&Followed>,
    ) {
        let key = self.keys.address();
        let read: BoxFuture<'_, anyhow::Result<Option<Due>>> = Box::pin(async {
            let block = self.chain.latest().await?;
            revouch_due(&block, &self.domain, key).await
        });
        let due = match read.await {
            Ok(Some(due)) => due,
            Ok(None) => return self.revouched = None,
            Err(e) => return warn!("reading the standby key's vouches failed: {e:#}"),
        };
        if self.revouched.is_some_and(|(epoch, at)| epoch == due.epoch && at.elapsed() < RESEND_AFTER) {
            return;
        }
        let Some(sending) = self.sending.clone() else {
            if !std::mem::replace(&mut self.unsent, true) {
                warn!(
                    epoch = due.epoch,
                    "the standby key keeps no vouch of signer epoch {}, and with no [liveness] caller this member sends \
                     none",
                    due.epoch
                );
            }
            return;
        };
        let asked = request(quoting, attestor, &self.keys, &self.domain, self.candidate, reached).await;
        let request = match asked {
            Ok(request) => request,
            Err(e) => return warn!("quoting the standby key for a vouch failed: {e:#}"),
        };
        let Some(registration) = self.vouched(&request, operator).await else {
            return warn!(epoch = due.epoch, "no operator or member vouched for the standby key: asking again later");
        };
        if Address::from(registration.voucher.address.0) != due.signer {
            let voucher = registration.voucher.address;
            return info!(%voucher, epoch = due.epoch, "the vouch is not the vault's signer's: asking again later");
        }
        let data = add_vouch_calldata(self.candidate, &registration);
        let sent = {
            let _one = self.sends.lock().await;
            sending.send(due.check, data.to_vec()).await
        };
        match sent {
            Ok(Some(tx)) => {
                info!(%tx, epoch = due.epoch, "sent the signer's vouch for the standby key under its epoch");
                self.revouched = Some((due.epoch, Instant::now()));
            }
            Ok(None) => warn!(epoch = due.epoch, "the standby check would refuse the vouch: asking again later"),
            Err(e) => warn!(epoch = due.epoch, "sending the standby key's vouch failed: {e:#}"),
        }
    }

    /// Notes for `standby_keys_single_epoch` how many of the set in effect's promotable standby keys rest on something
    /// besides the signer epoch in force. Before a turn is drawn there is no set in effect, and nothing is noted. A
    /// failed read leaves the episode as it was.
    pub(super) async fn watch_single_epoch(&mut self) {
        let read: BoxFuture<'_, anyhow::Result<Option<(u64, usize, usize)>>> = Box::pin(async {
            let members = self.turn_members().await?;
            if members.is_empty() {
                return Ok(None);
            }
            let keys: Vec<_> = members.into_iter().filter_map(|member| member.standby).collect();
            let block = self.chain.latest().await?;
            let (epoch, beyond) = rest_beyond_epoch(&block, &self.domain, &keys).await?;
            Ok(Some((epoch, keys.len(), beyond)))
        });
        match read.await {
            Ok(Some((epoch, keys, beyond))) => self.single_epoch.note(epoch, keys, beyond),
            Ok(None) => {}
            Err(e) => warn!("reading the set's standby keys' vouches failed: {e:#}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::capture_alerts_and_resolutions;

    /// The alert fires once while no key rests beyond the epoch in force, and resolves once one does.
    #[test]
    fn the_single_epoch_alert_fires_once_and_resolves_when_a_key_rests_beyond_the_epoch() {
        let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
        let mut episode = SingleEpoch::default();
        episode.note(1, 3, 0);
        episode.note(1, 3, 0);
        assert_eq!(alerts.try_recv().unwrap()["alert"], "standby_keys_single_epoch");
        assert!(alerts.try_recv().is_err(), "once an episode");
        episode.note(2, 3, 2);
        assert_eq!(resolved.try_recv().unwrap()["alert_resolved"], "standby_keys_single_epoch");
        episode.note(2, 3, 2);
        assert!(resolved.try_recv().is_err());
    }
}
