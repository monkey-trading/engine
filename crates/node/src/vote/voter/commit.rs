//! How the voter commits and reveals. While a challenge's commit window is open it decides once, keeps the decision
//! with a fresh salt, the challenge it was made for and the checked copy it read, synced, and commits. A kept decision
//! that no longer stands is set aside and the challenge decided afresh: one made for another challenge a
//! reorganisation put at the id, or one read from a copy the watcher has since set aside or checked again. An
//! abstention is decided again at each poll, and warns `vote_abstained` as it is first kept. The reveal takes the kept
//! answer, or one set aside, made for the challenge whose salt hides it under the commitment the chain holds: one read
//! from a copy since replaced still reveals a commitment that landed from it, and none decided for another challenge
//! is ever revealed as this one's.

use alloy::primitives::{B256, Bytes, U256};
use alloy::sol_types::SolCall;
use anyhow::{Context, anyhow};
use engine_core::types::Millis;
use rand::RngCore;
use rand::rngs::OsRng;
use tracing::{debug, info, warn};

use crate::custody::BlockRef;
use crate::vote::chain::{Challenge, Terms, Vote, VoteChain, commitCall, commitment_of, read, revealCall, rulesOfCall};
use crate::vote::copy::{Generation, checked, held_at};
use crate::vote::decide::{Decision, Inputs, Named, decide};
use crate::vote::store::{Opened, Record, Unrevealed};
use crate::vote::voter::episodes::{Step, show};
use crate::vote::voter::{Poll, Voter};

impl<C: VoteChain> Voter<C> {
    /// Decides challenge `id` once, keeping the decision and a fresh salt, and commits to it while the commit window is
    /// open, unless the chain refused the commitment before or the voter abstains, which it decides again at each poll.
    /// A kept decision that no longer stands is set aside, and the challenge decided afresh.
    pub(super) async fn commit(&mut self, poll: &mut Poll, terms: &Terms, id: u64, challenge: &Challenge) {
        let near_end = poll.time.saturating_add(terms.commit / 10) >= challenge.opening.commitEnds;
        let kept = match self.store.record(id).cloned() {
            Some(record) if !record.made_for(challenge) => {
                warn!(
                    challenge = id,
                    "the decision kept for challenge {id} was made for another challenge a reorganisation replaced at \
                     the id: it is set aside and this one decided afresh"
                );
                None
            }
            Some(record) if record.refused => return,
            Some(record) if record.decision.abstained => None,
            Some(record) => match checked(&self.copy) {
                Ok(current) if current.is_some() && current == record.copy => Some(record),
                Ok(_) => {
                    warn!(
                        challenge = id,
                        "the decision kept for challenge {id} was read from a copy of the log the watcher has since \
                         set aside or checked again: it is set aside and the challenge decided afresh"
                    );
                    None
                }
                Err(e) => return self.failed(Some(id), Step::Commit, &e),
            },
            None => None,
        };
        let record = match kept {
            Some(record) => record,
            None => {
                let stale = self.store.record(id).is_some_and(|record| !record.decision.abstained);
                if stale && let Err(e) = self.store.set_aside(id) {
                    return self.failed(Some(id), Step::Commit, &e);
                }
                match self.decided(poll, id, challenge, near_end).await {
                    Some(record) => record,
                    None => return,
                }
            }
        };
        let us = self.sender.account.address;
        let commitment = commitment_of(id, us, record.decision.answer, record.salt);
        let input: Bytes = commitCall { id: U256::from(id), commitment }.abi_encode().into();
        match self.chain.estimate(us, self.contract, input.clone()).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                match self.commit_closed(id).await {
                    Ok(true) => {
                        warn!(
                            challenge = id,
                            "the chain refuses the voter's commitment, for no weight at the challenge's snapshot or a \
                             closed commit window: it is not sent again"
                        );
                        if let Err(e) = self.store.put(id, Record { refused: true, ..record }) {
                            self.failed(Some(id), Step::Commit, &e);
                        }
                    }
                    Ok(false) => {
                        let refused = anyhow!(
                            "the chain refuses the commitment though its window is open and the voter has weight at \
                             the snapshot, as while other votes reserve its stake: it is tried again at the next poll"
                        );
                        self.failed(Some(id), Step::Commit, &refused);
                    }
                    Err(e) => self.failed(Some(id), Step::Commit, &e),
                }
                return;
            }
            Err(e) => return self.failed(Some(id), Step::Commit, &e),
        }
        // A commitment held back by a pending transaction is not watched for its reveal, since it was never sent.
        if self.sender.pending().is_some() {
            return debug!(challenge = id, "the commitment waits for a transaction the voter signed to be mined");
        }
        // Its reveal is watched, and kept so on disk, from before it is sent: a chain that stops reading, or a crash or
        // restart in an outage, still pages. A commitment that never lands drops the watch at the next poll's read.
        self.state.unrevealed.insert(id, Unrevealed::of(&challenge.opening, terms));
        if let Err(e) = self.keep_state() {
            warn!(challenge = id, "the reveal deadline was not kept before the commitment went out: {e:#}");
        }
        match self.send(poll, input).await {
            Ok(()) => {
                self.succeeded(Some(id), Step::Commit);
                info!(challenge = id, answer = ?record.decision.answer, "the voter committed its answer");
            }
            Err(e) => self.failed(Some(id), Step::Commit, &e),
        }
    }

    /// Decides challenge `id` at `poll`'s block and time and keeps the decision with a fresh salt, the challenge it was
    /// made for and the checked copy it read, synced, logging it; none while the decision waits, when it or its keeping
    /// fails, which warns, or when the voter abstains, which warns `vote_abstained` as it first keeps an abstention, and
    /// keeps again only for another reason.
    async fn decided(&mut self, poll: &Poll, id: u64, challenge: &Challenge, near_end: bool) -> Option<Record> {
        let (decision, copy) = match self.decision((poll.at, poll.time), id, challenge, near_end).await {
            Ok((Some(decision), copy)) => (decision, copy),
            Ok((None, _)) => {
                debug!(
                    challenge = id,
                    "the decision waits for the checked copy, its listings, the reference window or a source"
                );
                return None;
            }
            Err(e) => {
                self.failed(Some(id), Step::Decide, &e);
                return None;
            }
        };
        self.succeeded(Some(id), Step::Decide);
        let abstained = self.store.record(id).filter(|kept| kept.made_for(challenge) && kept.decision.abstained);
        let abstaining = abstained.map(|kept| kept.decision.reason.clone());
        if decision.abstained && abstaining.as_ref() == Some(&decision.reason) {
            return None;
        }
        show(&decision);
        let mut salt = [0u8; 32];
        if let Err(e) = OsRng.try_fill_bytes(&mut salt) {
            self.failed(Some(id), Step::Commit, &anyhow!("drawing a salt from the OS: {e}"));
            return None;
        }
        let opened = Opened::of(&challenge.opening);
        let deployment = self.state.deployment;
        let record = Record { decision, opened, salt: B256::from(salt), refused: false, deployment, copy };
        if let Err(e) = self.store.put(id, record.clone()) {
            self.failed(Some(id), Step::Commit, &e);
            return None;
        }
        if record.decision.abstained {
            if abstaining.is_none() {
                self.abstained(id, &record.decision.reason);
            }
            return None;
        }
        if abstaining.is_some() {
            info!(
                alert_resolved = "vote_abstained",
                challenge = id,
                "the voter reads challenge {id}'s venue after all"
            );
        }
        Some(record)
    }

    /// The decision of challenge `id` from the checked copy, the catalog, its rule set and the sources, at block `at`,
    /// whose time in seconds is `time`, with the generation of the checked copy it read, if any.
    /// Error cases:
    /// - the rule set or the copy does not read, or a source does not answer before the commit window's last tenth
    async fn decision(
        &mut self,
        (at, time): (BlockRef, u64),
        id: u64,
        challenge: &Challenge,
        near_end: bool,
    ) -> anyhow::Result<(Option<Decision>, Option<Generation>)> {
        let version = u64::try_from(challenge.tally.rulesVersion).context("a rule set version past u64")?;
        let rules = match self.rules.get(&version) {
            Some(rules) => rules.clone(),
            None => {
                let rules = read(&self.chain, at, self.contract, rulesOfCall { version: U256::from(version) }).await?;
                self.rules.entry(version).or_insert(rules).clone()
            }
        };
        let named = Named::of(&challenge.quote);
        let (copy, seq) = (self.copy.clone(), named.seq);
        let held = tokio::task::spawn_blocking(move || held_at(&copy, seq)).await.context("reading the copy")??;
        let now = Millis::try_from(time).context("a block time past the range of milliseconds")?.saturating_mul(1_000);
        let inputs = Inputs { catalog: &self.catalog, venues: &self.venues, sources: &self.sources };
        let decision = decide(&inputs, id, &named, (version, &rules), &held, (now, near_end)).await?;
        Ok((decision, held.generation()))
    }

    /// Reveals the voter's commitment in challenge `id` from the kept answer and salt, or one set aside, decided for
    /// `challenge`, that hash to `vote`'s commitment.
    pub(super) async fn reveal(&mut self, poll: &mut Poll, id: u64, challenge: &Challenge, vote: &Vote) {
        let us = self.sender.account.address;
        let hides = |record: &Record| {
            record.made_for(challenge) && commitment_of(id, us, record.decision.answer, record.salt) == vote.commitment
        };
        let found = match self.store.record(id).filter(|record| hides(record)).cloned() {
            Some(record) => Some(record),
            None => match self.store.aside(id) {
                Ok(aside) => aside.into_iter().find(|record| hides(record)),
                Err(e) => return self.failed(Some(id), Step::Reveal, &e),
            },
        };
        let Some(record) = found else {
            let lost = anyhow!(
                "the voter keeps no answer and salt decided for this challenge that hash to the commitment the chain \
                 holds"
            );
            return self.failed(Some(id), Step::Reveal, &lost);
        };
        let (answer, salt) = (record.decision.answer, record.salt);
        let input = revealCall { id: U256::from(id), answer: answer as u8, salt }.abi_encode().into();
        match self.send(poll, input).await {
            Ok(()) => {
                self.succeeded(Some(id), Step::Reveal);
                info!(challenge = id, ?answer, "the voter revealed its answer");
                self.close_unrevealed(id, false);
            }
            Err(e) => self.failed(Some(id), Step::Reveal, &e),
        }
    }
}
