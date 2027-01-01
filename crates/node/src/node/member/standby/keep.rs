//! The member's standby side beside its following: the record of an earlier promotion first, then
//! the standby keys, the member link, the liveness caller and the standby certificate, a promoted
//! start, and the key's registration.

use engine_core::types::Millis;
use tracing::{debug, info, warn};

use crate::handover::evidence::Quoting;
use crate::node::member::promoted::Resumed;
use crate::node::member::standby::{Standby, applies};
use crate::node::member::turn::{Opened, Stopping};
use crate::node::member::{Member, PostedHead, Sampling};
use crate::node::ready::Start;
use crate::standby::Followed;

impl<C: crate::checkpoints::CheckpointChain, H: PostedHead, T: Sampling> Member<'_, C, H, T> {
    /// Keeps the member's standby side beside its following: opens it once the rule applies, links the
    /// follower's copy to it, starts the member as the operator once a promotion makes its standby key
    /// the vault's signer, and otherwise registers the key while the schedule does not list it as
    /// promotable, asking `operator` first.
    /// Before the standby side opens, an earlier promotion's record decides first (`resume_promoted`):
    /// the member resumes as the operator, waits, or follows.
    /// Error cases:
    /// - the promoted start fails (see `start_promoted`), which consumes the standby side, or the copy
    ///   does not open for it
    pub(in crate::node::member) async fn keep_standby(
        &mut self,
        standby: &mut Option<Standby>,
        follower: &mut Option<Opened>,
        operator: Option<&Followed>,
    ) -> anyhow::Result<Kept> {
        if !applies(self.cfg) {
            return Ok(Kept::Follow);
        }
        let mut pending = None;
        if standby.is_none() {
            // On the heap, as the promoted start below: the member's wait holds no frame of either.
            match Box::pin(self.resume_promoted()).await {
                Ok(Resumed::Start(start)) => return Ok(Kept::Start(start)),
                Ok(Resumed::Wait) => return Ok(Kept::Wait),
                Ok(Resumed::None) => {}
                Err(e) if e.downcast_ref::<Stopping>().is_some() => return Err(e),
                // A copy whose tail an anchor names and this enclave's journal does not bind stays refused however
                // often it is read: the start stops under the Critical `log_tail_unauthenticated` it paged.
                Err(e) if unauthenticated_tail(&e) => return Err(e),
                Err(e) => {
                    // A record that stands unread must not let the member take a turn past it.
                    warn!("checking the promotion record failed, trying again: {e:#}");
                    return Ok(Kept::Wait);
                }
            }
            let (answering, metrics) = (self.answering.clone(), self.metrics.clone());
            let sends = (self.sends.clone(), self.operator_keys.clone());
            // The attestation the member link serves from its first answer is quoted at trusted time.
            let reached = self.reached().await.inspect_err(|e| warn!("no trusted time to quote at: {e:#}")).ok();
            let timing = (self.clock.clone(), self.collateral.clone(), reached);
            match Standby::open(self.cfg, &self.start, answering, metrics, sends, timing).await {
                Ok((opened, promotion)) => {
                    // Until the follower links the copy, an operator that handed its keys over answers
                    // from its log's last command: the successor may have no other member to ask.
                    if let Some((head, sealer)) =
                        self.handed.as_ref().and_then(|handed| handed.head).filter(|_| follower.is_none())
                    {
                        opened.copy().seed(head, sealer);
                    }
                    // What a follower of this member checked before a restart holds again, as while the operator is down.
                    match opened.restore_held(&self.operator_keys).await {
                        Ok(true) => info!("holding the operator key a follower checked before this member restarted"),
                        Ok(false) => {}
                        Err(e) => warn!("holding the operator key sealed before the restart failed: {e:#}"),
                    }
                    (*standby, pending) = (Some(opened), promotion)
                }
                Err(e) => {
                    warn!("opening the member's standby keys failed, trying again: {e:#}");
                    return Ok(Kept::Follow);
                }
            }
        }
        let Some(open) = standby.as_mut() else { return Ok(Kept::Follow) };
        if let Err(e) = open.supervise(self.cfg).await {
            warn!("restarting the member link and the liveness caller failed, trying again: {e:#}");
        }
        // The key this member handed over is its successor's, which it follows at once; a failed read is tried again at
        // the next pass.
        if let Some(key) = self.handed.as_ref().and_then(|handed| handed.key.clone()) {
            match open.seed_handed(&self.operator_keys, key).await {
                Ok(seeded) => {
                    match seeded {
                        true => info!("holding the operator key this member handed over"),
                        false => debug!("the vault's signer is no longer the enclave this member handed over"),
                    }
                    if let Some(handed) = self.handed.as_mut() {
                        handed.key = None;
                    }
                }
                Err(e) => warn!("holding the operator key this member handed over failed, trying again: {e:#}"),
            }
        }
        open.seal_held(&self.operator_keys);
        if let Some((replica, ..)) = follower.as_mut()
            && !replica.linked()
        {
            replica.link_with(open.copy());
        }
        let promotion = match pending {
            Some(promotion) => Some(promotion),
            None => open.promotion().await.unwrap_or_else(|e| {
                warn!("reading whether a promotion named this member failed: {e:#}");
                None
            }),
        };
        if let Some(promotion) = promotion {
            info!(
                turn = promotion.turn,
                position = promotion.position,
                "a promotion made this member's standby key the vault's signer"
            );
            // With no copy open, one the host left empty bootstraps from the followed operator's
            // archive, as the follow loop's own first open does.
            // A copy that does not replay is refused as the start's own rebuilds refuse it.
            let opened = match follower.take() {
                Some(opened) => opened,
                None => match self.open(operator).await {
                    Ok(opened) => opened,
                    Err(e) if crate::node::member::promoted::refused_for_good(&e) => {
                        let standby = standby.take().expect("open above");
                        let refused = e.context("the copy opened for the promotion");
                        return Err(crate::node::member::promoted::refuse_start(standby, &promotion, refused).await);
                    }
                    Err(e) => return Err(e.context("opening the copy for the promotion")),
                },
            };
            let standby = standby.take().expect("open above");
            let start = Box::pin(self.start_promoted(standby, promotion, opened, operator)).await?;
            return Ok(Kept::Start(Box::new(start)));
        }
        // A member makes its standby key promotable only over a copy its start would serve under this config.
        let copy = follower.as_ref().map(|(replica, ..)| replica.replica().engine());
        let served = crate::carry::boot::serves_copy(self.cfg, copy);
        let reached = self.reached().await;
        // The member link's vouches and the attestation's task read the time whether or not the key registers.
        if let Some(sample) = self.sample {
            open.sampled(sample);
        }
        if served && let Ok(reached) = reached {
            open.register(&Quoting::from(&self.cfg.tee), self.attestor.as_ref(), reached, operator).await;
        } else {
            // A pass that does not register reads nothing on which a re-vouch could rest.
            open.listed = false;
        }
        Ok(Kept::Follow)
    }

    /// Reads the set's keys for `standby_keys_single_epoch` and keeps the standby key vouched for under the current
    /// signer epoch (`Standby::upkeep`), asking `operator`, at `reached`. The member loop calls it on a pass that
    /// follows, outside the quiet span before the member's own turn, once it has resolved the operator.
    pub(in crate::node::member) async fn standby_upkeep(
        &self,
        standby: &mut Option<Standby>,
        operator: &Followed,
        reached: Millis,
    ) {
        if let Some(open) = standby.as_mut() {
            open.upkeep(&Quoting::from(&self.cfg.tee), self.attestor.as_ref(), reached, operator).await;
        }
    }
}

/// What the member does after its standby side's turn.
pub(in crate::node::member) enum Kept {
    /// Follow the operator.
    Follow,
    /// Start as the operator a promotion made it.
    Start(Box<Start>),
    /// Neither: an earlier promotion is unsettled.
    Wait,
}

/// Whether a promoted copy's restart was refused for a tail an anchor names and this enclave's journal does not bind
/// (`TailUnauthenticated`, `EndUnauthenticated`), for a line the enclave never writes (`LogMalformed`), or as not
/// standing as the keys it resealed name it (`PromotedCopyRefused`): reading the copy again refuses it again, so the
/// member stops, and the Critical `log_tail_unauthenticated` it paged leaves the copy to the operator.
pub(in crate::node::member) fn unauthenticated_tail(e: &anyhow::Error) -> bool {
    e.is::<crate::log::journal::frontier::TailUnauthenticated>()
        || e.is::<crate::log::journal::frontier::EndUnauthenticated>()
        || e.is::<crate::log::LogMalformed>()
        || e.is::<crate::node::member::promoted::PromotedCopyRefused>()
}

#[cfg(test)]
mod tests {
    /// A refused tail stops the member however the start's layers wrap it; any other failure lets it retry.
    #[test]
    fn a_refused_tail_stops_the_member_whatever_wraps_it() {
        use crate::log::journal::frontier::TailUnauthenticated;
        let refused = TailUnauthenticated { frontier: None, last: crate::log::Offset::start_of(7), named: Some(9) };
        let refused = anyhow::Error::from(refused).context("recovering the promoted copy").context("resuming");
        assert!(super::unauthenticated_tail(&refused), "{refused:#}");
        let refused = anyhow::anyhow!("the copy ends on a command no seal names");
        let refused = refused.context(crate::node::member::promoted::PromotedCopyRefused).context("resuming");
        assert!(super::unauthenticated_tail(&refused), "{refused:#}");
        assert!(!super::unauthenticated_tail(&anyhow::anyhow!("the vault cannot be read")));
    }
}
