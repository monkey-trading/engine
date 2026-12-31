//! This module keeps the member's standby key vouched for under the current signer epoch, and watches the set's keys.
//!
//! A strike leaves a key promotable while it holds a root vouch, or a vouch of an epoch that no strike marked
//! (`StandbyCheck.excluded`). When the vault's signer moves to a new epoch, the member asks that signer for a new
//! vouch. It sends the vouch to the schedule's check (`addVouch`) from its liveness caller's account, and the key keeps
//! its earlier vouches. Each member also raises Warning `standby_keys_single_epoch` while no promotable key in the
//! current set rests on more than the current epoch. A strike of that epoch would then leave no member to promote.

use std::time::{Duration, Instant};

use alloy::primitives::Address;
use anyhow::Context;
use engine_core::types::Millis;
use futures_util::future::BoxFuture;
use tracing::{info, warn};

use crate::handover::evidence::Quoting;
use crate::liveness::caller::Sending;
use crate::node::member::standby::Standby;
use crate::standby::Followed;
use crate::standby_key::chain::StandbyChain;
use crate::standby_key::chain::nameable::{Nameable, nameable_keys};
use crate::standby_key::chain::vouches::{Due, add_vouch_calldata, revouch_due};
use crate::standby_key::vouch::request;
use crate::tee::Attestor;

/// The time that the member waits after an attempt to have its key vouched for, before it tries again for the same
/// epoch. It is ten minutes. Each attempt quotes the key and asks the operator, so a failing operator is asked six
/// times an hour.
const RETRY_AFTER: Duration = Duration::from_secs(10 * 60);
/// The time between the member's reads of the set's keys for `standby_keys_single_epoch`. It is five minutes. The
/// alert follows vouches and strikes that change over hours, so a read on every stint would only add load.
const WATCH_EVERY: Duration = Duration::from_secs(5 * 60);
/// The longest that a read of the set's keys may take. It is thirty seconds, the length of two stints. A set at the
/// member limit reads well within it. The member gives up a longer read until the next one.
const WATCH_DEADLINE: Duration = Duration::from_secs(30);
/// The span before the member's own next turn in which it neither reads the set's keys nor tries to have its key
/// vouched for. It is three minutes, which is longer than a read and an attempt take together. Neither then delays
/// the member's take of the turn.
const QUIET_BEFORE_TURN: Duration = Duration::from_secs(3 * 60);
/// The longest that an attempt may spend quoting the key and asking the operator for its vouch. It is fifteen
/// seconds, one stint. A skip that names the member while an attempt runs waits for it, so the ask is bounded.
const ASK_DEADLINE: Duration = Duration::from_secs(15);

/// Returns whether a member that follows may read the set's keys and try to have its key vouched for. `reached` is
/// trusted time's lower bound, and `own_next` is the boundary of the member's own next turn. The member may unless
/// that boundary is less than `QUIET_BEFORE_TURN` away.
pub(in crate::node::member) fn upkeep_allowed(own_next: Option<Millis>, reached: Millis) -> bool {
    let quiet = Millis::try_from(QUIET_BEFORE_TURN.as_millis()).unwrap_or(Millis::MAX);
    own_next.is_none_or(|next| next.saturating_sub(reached) >= quiet)
}

/// The member's attempts to have its key vouched for under the current signer epoch.
#[derive(Debug, Default)]
pub(super) struct Revouching {
    /// The epoch of the last attempt, and when it began.
    last: Option<(u64, Instant)>,
}

impl Revouching {
    /// Returns whether an attempt for signer epoch `epoch` may begin at `now`. It may unless one began for that epoch
    /// less than `RETRY_AFTER` ago, whatever its outcome.
    pub(super) fn may_try(&self, epoch: u64, now: Instant) -> bool {
        self.last.is_none_or(|(tried, at)| tried != epoch || now.duration_since(at) >= RETRY_AFTER)
    }

    /// Records an attempt for signer epoch `epoch` beginning at `now`.
    pub(super) fn attempted(&mut self, epoch: u64, now: Instant) {
        self.last = Some((epoch, now));
    }

    /// Forgets the attempts once the key holds a vouch of the current epoch.
    pub(super) fn settled(&mut self) {
        self.last = None;
    }
}

/// The next step of an attempt to have the key vouched for under the current signer epoch.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Attempt<S> {
    /// The key holds a vouch of the current epoch, or needs none, so the attempts are forgotten.
    Settled,
    /// An attempt for the epoch began less than `RETRY_AFTER` ago.
    Waiting,
    /// The member follows no operator and does not vouch itself, so no one can be asked.
    NoOneToAsk,
    /// The member has no `[liveness]` caller to send the vouch for this signer epoch from.
    NoSender(u64),
    /// Ask for the signer's vouch that `Due` names, and send it from the sender `S`.
    Ask(Due, S),
}

/// Returns the next step of an attempt at `now`. `due` is what the key needs (`revouch_due`), `None` when it needs
/// nothing. `asks` is whether the member has anyone to ask for a vouch, and `sender` is its `[liveness]` caller.
pub(super) fn attempt<S>(
    due: Option<Due>,
    revouching: &Revouching,
    now: Instant,
    asks: bool,
    sender: Option<S>,
) -> Attempt<S> {
    let Some(due) = due else { return Attempt::Settled };
    if !revouching.may_try(due.epoch, now) {
        return Attempt::Waiting;
    }
    // With no one to ask, an attempt would only wait out `RETRY_AFTER`, so the next call that has someone tries.
    if !asks {
        return Attempt::NoOneToAsk;
    }
    match sender {
        Some(sender) => Attempt::Ask(due, sender),
        None => Attempt::NoSender(due.epoch),
    }
}

/// Returns whether the vouch of `voucher` is one that the key needs for `due`. Only the vault's current signer's is.
pub(super) fn signers_vouch(due: &Due, voucher: Address) -> bool {
    !due.signer.is_zero() && voucher == due.signer
}

/// The `standby_keys_single_epoch` episode. Its state is unknown at a start, so the first read raises the alert or
/// resolves an episode that an earlier run left open.
#[derive(Debug, Default)]
pub(super) struct SingleEpoch {
    /// Whether the episode is open, `None` before the first read.
    open: Option<bool>,
    /// When the last read of the set's keys began, whatever its outcome.
    read: Option<Instant>,
}

impl SingleEpoch {
    /// Returns whether the set's keys are due for a read at `now`. They are at the first call, and then once
    /// `WATCH_EVERY` has passed since the last read began.
    pub(super) fn due(&self, now: Instant) -> bool {
        self.read.is_none_or(|read| now.duration_since(read) >= WATCH_EVERY)
    }

    /// Records a read beginning at `now`, so the next waits `WATCH_EVERY` whatever this one finds.
    pub(super) fn begun(&mut self, now: Instant) {
        self.read = Some(now);
    }

    /// Takes a read of the current set (`Nameable`), in which `beyond` of `keys` promotable standby keys rest on more
    /// than signer epoch `epoch`. The alert is raised once an episode while none does, and resolved once one does.
    pub(super) fn note(&mut self, Nameable { epoch, keys, beyond }: Nameable) {
        if beyond > 0 {
            if self.open.replace(false) != Some(false) {
                info!(
                    alert_resolved = "standby_keys_single_epoch",
                    "{beyond} of the set's {keys} promotable standby keys rest on more than signer epoch {epoch}"
                );
            }
        } else if self.open.replace(true) != Some(true) {
            warn!(
                alert = "standby_keys_single_epoch",
                "none of the set's {keys} promotable standby keys rests on a root vouch or on another unstruck epoch \
                 than signer epoch {epoch}. A strike of that epoch would leave no member to promote until the \
                 timelock installs a signer"
            );
        }
    }
}

impl Standby {
    /// Reads the set's keys for `standby_keys_single_epoch` (`watch_single_epoch`). Then, while the last registration
    /// pass found the key promotable, has the key vouched for under the current signer epoch (`revouch`), asking
    /// `operator`. Quotes the request at `reached`, trusted time's lower bound.
    ///
    /// The member loop calls it only on a pass that follows, outside the quiet span before the member's own turn
    /// (`upkeep_allowed`). A take never waits for it, but a skip that names the member during it does. That wait is at
    /// most `WATCH_DEADLINE` for the read, `ASK_DEADLINE` for the ask and the time a send takes.
    pub(in crate::node::member) async fn upkeep(
        &mut self,
        quoting: &Quoting<'_>,
        attestor: &dyn Attestor,
        reached: Millis,
        operator: &Followed,
    ) {
        self.watch_single_epoch().await;
        if self.listed {
            self.revouch(quoting, attestor, reached, Some(operator)).await;
        }
    }

    /// Has the promotable standby key vouched for by the vault's signer when the key holds no vouch of the current
    /// signer epoch. The vouch is asked for as a registration's is, from the operator alone (`vouched_by_operator`),
    /// and taken only from the signer. Each attempt for an epoch waits `RETRY_AFTER` after the last, however it ended.
    /// Error cases:
    /// - none: a failed read, vouch or send is tried again at a later call
    async fn revouch(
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
            Ok(due) => due,
            Err(e) => return warn!("reading the standby key's vouches failed: {e:#}"),
        };
        let now = Instant::now();
        let asks = operator.is_some() || self.vouching.is_some();
        let (due, sending) = match attempt(due, &self.revouching, now, asks, self.sending.clone()) {
            Attempt::Settled => return self.revouching.settled(),
            Attempt::Waiting | Attempt::NoOneToAsk => return,
            Attempt::NoSender(epoch) => {
                if !std::mem::replace(&mut self.unsent, true) {
                    warn!(
                        epoch,
                        "the standby key holds no vouch of signer epoch {epoch}. This member has no [liveness] caller, \
                         so it sends none"
                    );
                }
                return;
            }
            Attempt::Ask(due, sending) => (due, sending),
        };
        self.revouching.attempted(due.epoch, now);
        let ask = async {
            let asked = request(quoting, attestor, &self.keys, &self.domain, self.candidate, reached).await;
            let request = asked.context("quoting the standby key for a vouch")?;
            anyhow::Ok(self.vouched_by_operator(&request, operator).await)
        };
        let registration = match tokio::time::timeout(ASK_DEADLINE, ask).await {
            Ok(Ok(Some(registration))) => registration,
            Ok(Ok(None)) => {
                return warn!(epoch = due.epoch, "the operator did not vouch for the standby key: asking again later");
            }
            Ok(Err(e)) => return warn!("{e:#}"),
            Err(_) => {
                return warn!(
                    epoch = due.epoch,
                    "asking for the standby key's vouch took longer than {ASK_DEADLINE:?}"
                );
            }
        };
        if !signers_vouch(&due, Address::from(registration.voucher.address.0)) {
            let voucher = registration.voucher.address;
            return info!(%voucher, epoch = due.epoch, "the vouch is not the vault's signer's: asking again later");
        }
        let data = add_vouch_calldata(self.candidate, &registration);
        let sent = {
            let _one = self.sends.lock().await;
            sending.send(due.check, data.to_vec()).await
        };
        match sent {
            Ok(Some(tx)) => info!(%tx, epoch = due.epoch, "sent the signer's vouch for the standby key"),
            Ok(None) => warn!(epoch = due.epoch, "the standby check would refuse the vouch: asking again later"),
            Err(e) => warn!(epoch = due.epoch, "sending the standby key's vouch failed: {e:#}"),
        }
    }

    /// Reads the current set's standby keys for `standby_keys_single_epoch`, every `WATCH_EVERY`. It counts the keys
    /// that a promotion past a strike of the current signer epoch could install, and those of them that rest on more
    /// than that epoch (`nameable_keys`). The members and their vouches are read at one block. Nothing is noted before
    /// a turn is drawn, or when the check has no `vouchesOf`. A read that fails or passes `WATCH_DEADLINE` leaves the
    /// episode as it was.
    pub(super) async fn watch_single_epoch(&mut self) {
        let now = Instant::now();
        if !self.single_epoch.due(now) {
            return;
        }
        self.single_epoch.begun(now);
        let read: BoxFuture<'_, anyhow::Result<Option<Nameable>>> = Box::pin(async {
            let block = self.chain.latest().await?;
            nameable_keys(&block, &self.domain).await
        });
        match tokio::time::timeout(WATCH_DEADLINE, read).await {
            Ok(Ok(Some(read))) => self.single_epoch.note(read),
            Ok(Ok(None)) => {}
            Ok(Err(e)) => warn!("reading the set's standby keys' vouches failed: {e:#}"),
            Err(_) => warn!("reading the set's standby keys' vouches took longer than {WATCH_DEADLINE:?}"),
        }
    }
}

#[cfg(test)]
mod tests;
