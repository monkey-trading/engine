//! The standby keys the operator takes a member's statuses on, and their ML-DSA-65 halves, from the
//! member's `engine.standby.v2` attestation, which this enclave verifies as a vouch checks it.
//!
//! A member with no promotable standby key, as after a promotion consumed its registration or a release
//! move voided it: until its candidate registers the new key, the member's statuses count when they are
//! signed, on both halves, by the key whose attestation this enclave verified.
//!
//! A member with a promotable standby key: its statuses count on both halves once the attestation of that
//! key verifies, and from then on only on both. Until it does, as while the member's vendor collateral does
//! not answer, they count on the ECDSA key the schedule lists, under the Warning `standby_key_unattested`
//! naming the member, so the operator's liveness never waits on a member's collateral. An attestation whose
//! quote did not verify is checked again only once the member serves another, which it quotes afresh once a
//! turn, shortly before each boundary, and before its collateral lapses (`node::member::standby`).
//!
//! A member link that does not answer the members read's attestation question, as one reopening after a
//! handover, raises no Warning: its first answered status asks it again before that status counts
//! (`status_pq`), so the outgoing operator's first status counts on both halves.
//!
//! Each standby key's ML-DSA-65 key, once either attestation verified it, is kept for as long as the
//! members read names that key for that member, promotable or attested, across the process's turns
//! (`node::run` holds the `Kept`), so a key the operator verified before its registration landed, or in an
//! earlier turn, keeps both halves.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};

use alloy::primitives::B256;
use anyhow::{Context, anyhow, bail, ensure};
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;
use futures_util::future::join_all;
use tracing::{debug, info, warn};

use crate::liveness::chain::{Member, standby_holder};
use crate::liveness::link::{Asking, Reply, Request, describe};
use crate::liveness::operator::{Operator, STATUS_TIMEOUT};
use crate::standby_key::chain::{AgreedBlock, StandbyChain, StandbyDomain, registered_release, release_approved};
use crate::standby_key::vouch::admit;

/// What a failed check read of the candidate's registration before it failed: its registered release,
/// and whether the timelock approved that release once that was read. Every failure after the
/// registration read carries it, so a kept key whose release it shows moved is refuted whatever read
/// fails after it.
#[derive(Debug)]
struct Registration {
    registered: Option<B256>,
    approved: Option<bool>,
}

impl std::fmt::Display for Registration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.registered {
            Some(release) => write!(f, "the candidate's registered release is {release}")?,
            None => write!(f, "the candidate is not registered")?,
        }
        match self.approved {
            Some(true) => write!(f, ", approved"),
            Some(false) => write!(f, ", not approved"),
            None => Ok(()),
        }
    }
}

impl Registration {
    /// Whether what the check read refutes a kept key that proved `release`.
    fn moved(&self, release: B256) -> bool {
        self.registered != Some(release) || self.approved == Some(false)
    }
}

/// The member link did not answer the attestation question, as while it is not up.
#[derive(Debug)]
struct Unanswered;

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the member link did not answer")
    }
}

/// The attested keys this enclave verified, by candidate, with the release each quote proved and the
/// ML-DSA-65 key it bound, and the candidates whose latest re-check failed: a failed re-check keeps the key
/// until a check refutes it. Beside them, by member and standby key, the ML-DSA-65 key either attestation
/// verified, the promotable keys' attestations that failed their quote check, and the open
/// `standby_key_unattested` episodes, each kept only while the members read names that key for that member.
#[derive(Default)]
pub(crate) struct Kept(Mutex<Held>);

#[derive(Default)]
struct Held {
    keys: BTreeMap<AccountId, (AccountId, B256, PqPublicKey)>,
    failing: BTreeSet<AccountId>,
    /// By member and standby key.
    verified: BTreeMap<(AccountId, AccountId), PqPublicKey>,
    /// The nonce of the attestation whose quote last failed, by member and promotable standby key.
    stale: BTreeMap<(AccountId, AccountId), u64>,
    /// The promotable keys whose member link did not answer the members read's attestation question, with the
    /// read's deployment: asked again with the member's first answered status.
    pending: BTreeMap<(AccountId, AccountId), StandbyDomain>,
    /// The members and promotable keys whose statuses count on ECDSA alone, each an open
    /// `standby_key_unattested` episode.
    unattested: BTreeSet<(AccountId, AccountId)>,
}

impl Kept {
    /// Whether this is the first failed re-check of `candidate`'s key since one last passed.
    pub(super) fn first_failure(&self, candidate: AccountId) -> bool {
        self.with(|held| held.failing.insert(candidate))
    }

    fn with<T>(&self, f: impl FnOnce(&mut Held) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Keeps `pq`, which an attestation verified for `member`'s standby `key`, and ends the key's open
    /// `standby_key_unattested` episode, returning whether one was open.
    fn verified(&self, (member, key): (AccountId, AccountId), pq: &PqPublicKey) -> bool {
        self.with(|held| {
            held.verified.insert((member, key), pq.clone());
            held.unattested.remove(&(member, key))
        })
    }

    /// Forgets every verified key, stale attestation and open episode whose member and key `named`, the pairs
    /// the members read names, no longer holds, and returns the episodes it ends.
    fn retain(&self, named: &BTreeSet<(AccountId, AccountId)>) -> Vec<(AccountId, AccountId)> {
        self.with(|held| {
            held.verified.retain(|pair, _| named.contains(pair));
            held.stale.retain(|pair, _| named.contains(pair));
            held.pending.retain(|pair, _| named.contains(pair));
            let ended = held.unattested.iter().filter(|pair| !named.contains(pair)).copied().collect();
            held.unattested.retain(|pair| named.contains(pair));
            ended
        })
    }
}

impl<C: StandbyChain, A: Asking> Operator<C, A> {
    /// `listed` at `block`, each other member given the ML-DSA-65 half of its standby key once this enclave
    /// verified the attestation its member link answers with: of its promotable key (`promotable_pq`), or,
    /// for one with no promotable key, of the key the link attests (`attested_key`), which becomes its
    /// standby key. One with no promotable key that this enclave cannot verify keeps the key an earlier read
    /// verified, until a check refutes it (`refuted`), and otherwise none, and its statuses count for
    /// nothing. A re-check that fails logs at `warn` once until one passes again.
    pub(super) async fn attested(
        &self,
        block: &impl AgreedBlock,
        domain: &StandbyDomain,
        listed: Vec<Member>,
    ) -> Vec<Member> {
        let attest = |mut member: Member| async move {
            if member.endpoint.is_empty() || member.admin_key == self.admin {
                return member;
            }
            if let Some(key) = member.standby {
                member.standby_pq = self.promotable_pq((block, domain), &member, key, false).await;
                return member;
            }
            match self.attested_key(block, domain, &member, None).await {
                Ok((key, release, pq)) => {
                    debug!(member = %member.candidate, %key, "taking the member's statuses on its attested key");
                    self.kept.with(|held| {
                        held.keys.insert(member.candidate, (key, release, pq.clone()));
                        held.failing.remove(&member.candidate);
                    });
                    if self.kept.verified((member.candidate, key), &pq) {
                        info!(alert_resolved = "standby_key_unattested", member = %member.candidate, %key, "the member's standby key's attestation verified: its statuses count on both halves");
                    }
                    (member.standby, member.standby_pq) = (Some(key), Some(pq));
                }
                Err(e) => {
                    let held = self.kept.with(|held| held.keys.get(&member.candidate).cloned());
                    match held {
                        None => {
                            debug!(member = %member.candidate, "no attested standby key to take statuses on: {e:#}")
                        }
                        Some((key, release, pq))
                            if !e.downcast_ref::<Registration>().is_some_and(|r| r.moved(release))
                                && !self.refuted(block, domain, &member, (key, release)).await =>
                        {
                            if self.kept.first_failure(member.candidate) {
                                warn!(member = %member.candidate, %key, "re-checking the member's attested standby key failed, so the key stays until a check refutes it: {e:#}");
                            }
                            (member.standby, member.standby_pq) = (Some(key), Some(pq));
                        }
                        Some(_) => {
                            debug!(member = %member.candidate, "the attested standby key is refuted: {e:#}");
                            self.kept.with(|held| {
                                held.keys.remove(&member.candidate);
                                held.failing.remove(&member.candidate);
                            });
                        }
                    }
                }
            }
            member
        };
        let members = join_all(listed.into_iter().map(attest)).await;
        let named = members.iter().filter_map(|member| Some((member.candidate, member.standby?))).collect();
        for (member, key) in self.kept.retain(&named) {
            info!(alert_resolved = "standby_key_unattested", %member, %key, "the members read no longer names the key");
        }
        members
    }

    /// The ML-DSA-65 half of `member`'s promotable standby `key`: the one kept once an attestation of the key
    /// verified, as before it was registered, or the one its attestation binds once this enclave verifies it
    /// now at `block` (`attested_key`). `None` while it does not verify: the member's statuses then count on the
    /// ECDSA key the schedule lists, under the Warning `standby_key_unattested` (`unattested`), raised once and
    /// resolved once it verifies, whether or not this process raised it. A link that did not answer, unless it
    /// has just answered a status (`answered`), raises nothing: its next answered status asks again
    /// (`status_pq`).
    async fn promotable_pq(
        &self,
        (block, domain): (&impl AgreedBlock, &StandbyDomain),
        member: &Member,
        key: AccountId,
        answered: bool,
    ) -> Option<PqPublicKey> {
        let candidate = member.candidate;
        if let Some(pq) = self.kept.with(|held| held.verified.get(&(candidate, key)).cloned()) {
            return Some(pq);
        }
        match self.attested_key(block, domain, member, Some(key)).await {
            Ok((_, _, pq)) => {
                // A restart forgets which episodes it raised, so every first verification ends the key's.
                self.kept.verified((candidate, key), &pq);
                info!(alert_resolved = "standby_key_unattested", member = %candidate, %key, "the member's standby key's attestation verified: its statuses count on both halves");
                Some(pq)
            }
            Err(e) if !answered && e.downcast_ref::<Unanswered>().is_some() => {
                debug!(member = %candidate, %key, "asking the member's attestation again with its first status: {e:#}");
                self.kept.with(|held| held.pending.insert((candidate, key), *domain));
                None
            }
            Err(e) => self.unattested((candidate, key), e),
        }
    }

    /// The ML-DSA-65 half `member`'s answered status is checked on: the members read's, one verified since, or,
    /// for a promotable key whose link did not answer that read's attestation question, the one its attestation
    /// binds once this enclave verifies it now, at the latest agreed block. `None` while there is none, the status
    /// counting on the ECDSA key alone (`promotable_pq`). The question stays pending until its check ends, verified
    /// or warned of, so a round that ends first leaves it to the member's next status.
    pub(super) async fn status_pq(&self, member: &Member) -> Option<PqPublicKey> {
        let key = member.standby?;
        if let Some(pq) = member.standby_pq.clone() {
            return Some(pq);
        }
        let pair = (member.candidate, key);
        let (verified, pending) =
            self.kept.with(|held| (held.verified.get(&pair).cloned(), held.pending.get(&pair).copied()));
        if verified.is_some() {
            return verified;
        }
        let domain = pending?;
        let checked = match self.chain.latest().await {
            Ok(block) => self.promotable_pq((&block, &domain), member, key, true).await,
            Err(e) => self.unattested(pair, e.context("reading the chain to check the member's attestation")),
        };
        self.kept.with(|held| held.pending.remove(&pair));
        checked
    }

    /// Counts `member`'s statuses on its promotable standby `key`'s ECDSA half alone for `why`, under the Warning
    /// `standby_key_unattested`, raised once an episode.
    fn unattested(&self, (member, key): (AccountId, AccountId), why: anyhow::Error) -> Option<PqPublicKey> {
        if self.kept.with(|held| held.unattested.insert((member, key))) {
            warn!(alert = "standby_key_unattested", %member, %key, "the member's promotable standby key's attestation has not verified, so its statuses count on the ECDSA key the schedule lists until it does: {why:#}");
        }
        None
    }

    /// Whether `block` refutes the attested `key` of `member`, which proved `release`: the schedule has
    /// taken it, or its candidate's registered release is another, or no longer approved. The registered
    /// release is compared before the approval is read, so one that moved refutes the key whatever read
    /// fails after it; a read that fails refutes nothing.
    async fn refuted(
        &self,
        block: &impl AgreedBlock,
        domain: &StandbyDomain,
        member: &Member,
        (key, release): (AccountId, B256),
    ) -> bool {
        let moved = match registered_release(block, domain, member.candidate).await {
            Ok(registered) if registered != Some(release) => true,
            Ok(_) => release_approved(block, domain, member.candidate, release).await.is_ok_and(|approved| !approved),
            Err(_) => false,
        };
        moved || standby_holder(block, domain.schedule, key).await.is_ok_and(|holder| holder.is_some())
    }

    /// The standby key `member`'s link attests, with the release its quote proves and the ML-DSA-65 key it
    /// binds, once its `engine.standby.v2` quote verifies at trusted time as a vouch's does
    /// (`vouch::admit`), names the member, and proves the release its candidacy registered, approved for
    /// it; and, for a member with no `promotable` key, the schedule never took the key, so a key a
    /// promotion consumed or a release move voided never counts again, or, with one, the attested key is
    /// that key, in an attestation other than the one whose quote last failed for it (`Held::stale`).
    /// Every failure after the registered release is read carries what the check read of the registration
    /// (`Registration`).
    /// Error cases:
    /// - this enclave has no sealed platform or trusted time sample to verify against
    /// - the member does not answer within `STATUS_TIMEOUT`, answers no attestation, or a check fails
    /// - the member serves the attestation of its promotable key whose quote failed before
    /// - a read fails
    async fn attested_key(
        &self,
        block: &impl AgreedBlock,
        domain: &StandbyDomain,
        member: &Member,
        promotable: Option<AccountId>,
    ) -> anyhow::Result<(AccountId, B256, PqPublicKey)> {
        let (provider, cpu_models, platform) = self.platform.as_ref().context("this enclave has no sealed platform")?;
        let at = self.trusted.since_sample_ms().context("no trusted time sample to verify the quote at")?;
        let asked = tokio::time::timeout(STATUS_TIMEOUT, self.asking.ask(&member.endpoint, &Request::Attestation));
        let reply = match asked.await {
            Ok(Ok(reply)) => reply,
            Ok(Err(e)) => return Err(e.context(Unanswered)),
            Err(_) => return Err(anyhow!("no answer within {STATUS_TIMEOUT:?}").context(Unanswered)),
        };
        let Reply::Attestation { request } = reply else { bail!("no attestation: {}", describe(&reply)) };
        let candidate = member.candidate;
        ensure!(request.candidate == candidate, "the attestation is candidate {}'s", request.candidate);
        if let Some(promotable) = promotable {
            ensure!(request.key == promotable, "the attestation is of standby key {}, not {promotable}", request.key);
            let stale = self.kept.with(|held| held.stale.get(&(candidate, promotable)) == Some(&request.nonce));
            ensure!(
                !stale,
                "the member serves the attestation whose quote did not verify, checked again once it serves another"
            );
        }
        let checked = admit(&request, domain, (*provider, cpu_models, platform), at / 1000);
        let (release, identity) = checked.inspect_err(|_| {
            if let Some(promotable) = promotable {
                self.kept.with(|held| held.stale.insert((candidate, promotable), request.nonce));
            }
        })?;
        let quoted = B256::from(release.id());
        let pq = identity.pq_key().cloned().context("an attestation binds the ML-DSA-65 key")?;
        let registered = registered_release(block, domain, member.candidate).await?;
        let read = |approved| Registration { registered, approved };
        if registered != Some(quoted) {
            return Err(anyhow!("the quote proves release {quoted}, not the registered one").context(read(None)));
        }
        let approved = release_approved(block, domain, member.candidate, quoted).await.context(read(None))?;
        if !approved {
            return Err(anyhow!("the quote's release {quoted} is not approved").context(read(Some(false))));
        }
        if promotable.is_none() {
            let holder = standby_holder(block, domain.schedule, request.key).await.context(read(Some(true)))?;
            if holder.is_some() {
                return Err(anyhow!("the schedule has taken standby key {}", request.key).context(read(Some(true))));
            }
        }
        Ok((request.key, quoted, pq))
    }
}
