//! This module advances each suspect's course by one step at every poll.
//!
//! At each step, the checker does what applies to the suspect:
//!
//! - It moves the suspect onto a new rule set, and judges it again.
//! - It lets the suspect go once the checkpoint that the store holds over it is past its window, whatever the judge
//!   found of that checkpoint. Only a checkpoint that the judge agreed covers the suspect (`judged`).
//! - It checks the suspect on its published history once that history is published (`history`).
//! - It holds the suspect to the checked copy at every poll until a challenge takes it (`copied`). It pages the
//!   suspect once both checks put it outside. It lets the suspect go once the copy holds another command at its seq.
//! - It challenges the suspect in its covering checkpoint (`send`). That happens once the copy is read again, and
//!   while the latest block still holds the suspect's rule set and checkpoint.
//!
//! # After a challenge
//!
//! A challenge that the watcher landed, or sent with its landing not known, may take up to `LANDING_FOR`, ten minutes,
//! to show on the chain. Its checkpoint stays busy until then. After that, the quote is challenged again. Once the
//! chain shows the quote challenged, the checker follows the challenge while it is open. The suspect goes once a vote
//! decides the challenge or the challenge ends, and `TAKEN_FOR`, an hour, has passed since a read first showed the
//! quote taken. The suspect also goes once that hour has passed while the store does not hold its checkpoint, which an
//! upheld challenge strikes. The suspect is challenged again only when a reorganisation undoes its challenge.
//!
//! # Order and limits
//!
//! A check may find that a suspect should end while the copy cannot yet say the suspect's class. That check is stored
//! (`Progress::ends`). At every poll it is tried again before any other step, and before any history work, until the
//! copy can say. When the rule set moves first, the first check is made again under the new rule set
//! (`check::recheck`).
//!
//! A poll sends at most one challenge's transactions. It sends none while a transaction that the challenger signed may
//! still hold its nonce (`nonces`). While a challenge of a checkpoint is open, the other suspects that the checkpoint
//! covers wait, because one challenge upheld strikes the checkpoint's epoch whole.

use std::collections::BTreeSet;

use alloy::primitives::U256;
use engine_core::types::AssetClass;
use tracing::{info, warn};

use crate::custody::BlockRef;
use crate::vote::chain::VoteChain;
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::quotes::alerts;
use crate::watch::quotes::challenge::{self, Challenged, Checkpoints, Posting};
use crate::watch::quotes::check::{self, Progress, Rebased, Rules, Suspect};
use crate::watch::quotes::checker::Checker;
use crate::watch::quotes::checker::copied::Copied;
use crate::watch::quotes::checker::suspects::{Quoted, quoted};
use crate::watch::quotes::judged::{CheckpointId, Judged};
use crate::watch::quotes::nonces::Unsaved;

/// How long a suspect stays after a read first showed it challenged, decided or with its challenge ended, an hour, in
/// seconds of the agreed block's time. A reorganisation that undoes its challenge then still finds the suspect stored.
const TAKEN_FOR: u64 = 3_600;
/// How long a challenge that the watcher landed may take to show at the agreed block, ten minutes, in seconds of the
/// agreed block's time. It also sets how long a stored transaction may hold back new challenges before
/// `watch_quote_challenger_held` is raised.
pub(super) const LANDING_FOR: u64 = 600;
/// How long a suspect may stay uncovered before the watcher warns, an hour, in seconds of the agreed block's time.
const UNCOVERED_FOR: u64 = 3_600;

/// What happens to a suspect at a step of its course.
pub(super) enum Fate {
    Keep,
    /// The suspect is let go, for the reason given.
    End(String),
}

/// One poll's reads and limits.
pub(super) struct Round {
    pub observed: (BlockRef, u64),
    pub checkpoints: Checkpoints,
    /// The checkpoints in which a challenge is open, or in which one that the watcher landed has yet to show.
    pub busy: BTreeSet<u64>,
    /// Whether the poll has tried a challenge.
    pub tried: bool,
    /// The number of the challenger's calls that the poll sent.
    pub sent: u64,
    /// The challenge prepared, given by its quote, its checkpoint and the most that it pays as its bond. It goes out
    /// once every suspect is back.
    pub ready: Option<(Quoted, CheckpointId, U256)>,
    /// The current rule set, which is every suspect's own once its step has moved it onto that rule set.
    pub rules: Rules,
    /// Whether a transaction that the challenger signed may still hold its nonce. While it may, nothing new goes out.
    pub nonce_held: bool,
}

impl Checker {
    /// Advances each suspect by one step, at the agreed block `observed`, under `rules` and over the checkpoints that
    /// the judge found, `judged`. It first takes every suspect up to its published history, then runs the histories
    /// that are due. It then takes every suspect up to its challenge, so that every checkpoint in which a challenge is
    /// open is known. Last, it sends the challenge prepared, once every suspect is back (`send`). While a transaction
    /// that the challenger signed holds its nonce, it sees to the stored transactions instead (`held`).
    ///
    /// A suspect whose step fails stays stored, and is taken on at the next poll. Returns the poll's reads of the
    /// store. Returns `None` before a read has shown that the vote judges the vault's store.
    /// Error cases:
    /// - The stored file cannot be written before a challenge is sent.
    /// - The challenger's stored transactions cannot be saved (`nonces::Unsaved`). That stops the poll once every
    ///   suspect is back.
    pub(super) async fn settle(
        &mut self,
        chain: &impl VoteChain,
        observed: (BlockRef, u64),
        (rules, judged): (&Rules, &Judged),
    ) -> anyhow::Result<Option<Checkpoints>> {
        let Some(store) = self.store else { return Ok(None) };
        let checkpoints = Checkpoints::at(observed.0, observed.1, store);
        let (busy, tried, sent, ready, rules_held) = (BTreeSet::new(), false, 0, None, rules.clone());
        let mut round = Round { observed, checkpoints, busy, tried, sent, ready, rules: rules_held, nonce_held: false };
        // A failed save of the stored transactions stops the poll, once every suspect is back as it was.
        let mut unsaved = None;
        // Each suspect keeps its place. Only a suspect whose step gave `Fate::Keep` goes on to its challenge. A
        // suspect whose step failed waits for the next poll.
        let suspects = self.suspects.take();
        let before: Vec<Judging> = suspects.iter().map(judging).collect();
        let (mut kept, mut stepped, mut going, mut places) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (place, mut suspect) in suspects.into_iter().enumerate() {
            let step = self.before_history(chain, (rules, judged), &mut round, &mut suspect).await;
            match step.or_else(|e| sift(Err(e), &mut unsaved).map(Some)) {
                Ok(None) => {
                    going.push(suspect);
                    places.push(place);
                }
                Ok(Some(Fate::Keep)) => stepped.push((place, suspect)),
                Ok(Some(fate)) => kept.extend(settled(suspect, Ok(fate)).map(|suspect| (place, suspect))),
                Err(e) => kept.extend(settled(suspect, Err(e)).map(|suspect| (place, suspect))),
            }
        }
        let steps = self.histories(&mut going, (observed.1, rules)).await;
        for ((place, mut suspect), step) in places.into_iter().zip(going).zip(steps) {
            let fate = match step {
                None => self.after_history(&mut suspect, rules),
                Some(fate) => fate,
            };
            match fate {
                Ok(Fate::Keep) => stepped.push((place, suspect)),
                fate => kept.extend(settled(suspect, fate).map(|suspect| (place, suspect))),
            }
        }
        stepped.sort_by_key(|(place, _)| *place);
        round.nonce_held = match self.nonce_held(chain, observed).await {
            Ok(held) => held,
            Err(e) => {
                unsaved.get_or_insert(e);
                true
            }
        };
        for (place, mut suspect) in stepped {
            let fate = match unsaved {
                Some(_) => Ok(Fate::Keep),
                None => self.challenge(chain, &mut round, &mut suspect).await,
            };
            kept.extend(settled(suspect, sift(fate, &mut unsaved)).map(|suspect| (place, suspect)));
        }
        let changed = |(place, suspect): &(usize, Suspect)| judging(suspect) != before[*place];
        self.dirty |= kept.len() != before.len() || kept.iter().any(changed);
        self.suspects.restore(kept.into_iter().map(|(_, suspect)| suspect));
        if let Some(e) = unsaved {
            return Err(e);
        }
        if round.nonce_held {
            self.tend(chain, observed.0).await?;
        } else if let Some(ready) = round.ready.take() {
            self.send(chain, &mut round, ready).await?;
        }
        self.forget_reads();
        let suspects = &self.suspects;
        self.reading.retain(|_, reading| suspects.contains(&reading.quote));
        Ok(Some(round.checkpoints))
    }

    /// Runs `suspect`'s step up to its published history. Returns its fate at this poll, or `None` for a suspect that
    /// goes on.
    /// Error cases:
    /// - The chain cannot be read.
    async fn before_history(
        &mut self,
        chain: &impl AvailabilityChain,
        (rules, judged): (&Rules, &Judged),
        round: &mut Round,
        suspect: &mut Suspect,
    ) -> anyhow::Result<Option<Fate>> {
        // A check that found that the suspect should end stands until the copy gives a class. The check stands only
        // while the rule set that it was made under is current, and gives the window and the tolerance that the
        // suspect stores. A reorganisation of the chain can put other terms under the same version. Otherwise, the
        // first check is made again under the current rule set before anything else, whatever the rule set moved.
        if let Some(deferred) = suspect.progress.ends.take() {
            if deferred.rules == rules.version && suspect.same_terms(rules) {
                return Ok(Some(self.decided(suspect, rules, deferred.how)?));
            }
            info!(
                seq = suspect.seq,
                market = suspect.market,
                source = suspect.source,
                rules = rules.version,
                "the decision to let a quote go, stored under rule set {}, does not stand under the current rule \
                 set's terms: the quote is judged again",
                deferred.rules
            );
            let rechecked = check::recheck(&self.record.lock().expect("the record's lock"), suspect, rules);
            if rechecked == Rebased::Inside {
                let how = format!("under rule set {} the quote lies within the watcher's record", rules.version);
                return Ok(Some(self.decided(suspect, rules, how)?));
            }
            if rechecked == Rebased::Unjudged {
                return Ok(Some(Fate::End(self.unjudged(suspect, rules))));
            }
        }
        // A challenge that stands is judged by the rule set that it recorded. Only a suspect whose challenge is gone is
        // judged again.
        if (suspect.progress.taken_since.is_some() || suspect.progress.landed.is_some())
            && let Some(fate) = self.follow_taken(chain, round, suspect).await?
        {
            return Ok(Some(fate));
        }
        let rebased = check::rebase(&self.record.lock().expect("the record's lock"), suspect, rules);
        match rebased {
            Rebased::Unchanged => {}
            Rebased::Inside => {
                let how = format!("under rule set {} the quote lies within the watcher's record", rules.version);
                return Ok(Some(self.decided(suspect, rules, how)?));
            }
            Rebased::Unjudged => return Ok(Some(Fate::End(self.unjudged(suspect, rules)))),
            Rebased::Moved => info!(
                seq = suspect.seq,
                market = suspect.market,
                source = suspect.source,
                rules = suspect.rules_version,
                "rule set {} moves the window or the tolerance of a quote outside the watcher's record: it is checked \
                 on its published history again",
                rules.version
            ),
        }
        // The checkpoint that the store holds over a quote is the only checkpoint that can take its challenge. Once it
        // is past its window, no checkpoint can, whether the judge agreed it or not.
        if let Some(posting) = cover(chain, judged, round, suspect).await?
            && posting.settled
        {
            return Ok(Some(Fate::End(format!("the checkpoint at {} over the quote is past its window", posting.seq))));
        }
        Ok(None)
    }

    /// Runs `suspect`'s step once its published history puts it outside, up to its challenge. Unless a challenge has
    /// taken the suspect, the step holds it to the checked copy. It pages the suspect once the copy, read again, holds
    /// the quote.
    ///
    /// A paged suspect whose last false-quote line named another rule set's version logs that line again. It does so
    /// only once a fresh read of the copy holds the quote under the suspect's class. While the copy cannot say, the
    /// line waits.
    /// Error cases:
    /// - The copy cannot be read.
    fn after_history(&mut self, suspect: &mut Suspect, rules: &Rules) -> anyhow::Result<Fate> {
        if suspect.progress.taken_since.is_some() || suspect.progress.landed.is_some() {
            return Ok(Fate::Keep);
        }
        let log = !suspect.progress.paged || suspect.progress.logged_rules != Some(suspect.rules_version);
        match self.copied(suspect, log, rules)? {
            Copied::Gone(how) => return Ok(Fate::End(how)),
            Copied::Holds if log => alerts::page(suspect),
            Copied::Holds | Copied::Waits | Copied::Reclassed => {}
        }
        Ok(Fate::Keep)
    }

    /// Follows `suspect`, which the chain showed challenged or decided, or whose challenge the watcher landed. Returns
    /// its fate while the challenge stands. Returns `None` once the challenge is gone, so that the suspect is paged and
    /// challenged again.
    /// Error cases:
    /// - The chain cannot be read.
    async fn follow_taken(
        &mut self,
        chain: &impl AvailabilityChain,
        round: &mut Round,
        suspect: &mut Suspect,
    ) -> anyhow::Result<Option<Fate>> {
        let (at, time) = round.observed;
        let posting = match suspect.progress.covered {
            Some(covered) => round.checkpoints.named(chain, suspect.seq, covered).await?,
            None => None,
        };
        let Some(posting) = posting else {
            // An upheld challenge strikes the checkpoint that it was opened in.
            suspect.progress.landed = None;
            let since = *suspect.progress.taken_since.get_or_insert(time);
            return Ok(Some(if time.saturating_sub(since) >= TAKEN_FOR {
                Fate::End("the checkpoint over the challenged quote is no longer held".to_owned())
            } else {
                Fate::Keep
            }));
        };
        let ids = (suspect.progress.challenge, suspect.progress.challenges_before);
        let shown = challenge::challenged(chain, at, self.vote, (posting.epoch, &suspect.named()), ids).await?;
        self.count_shown(chain, at, suspect, shown).await?;
        match shown {
            Challenged::Open(id) => {
                taken(suspect, (posting.seq, Some(id)), time);
                round.busy.insert(posting.seq);
                Ok(Some(Fate::Keep))
            }
            Challenged::Decided => {
                let since = taken(suspect, (posting.seq, None), time);
                Ok(Some(if time.saturating_sub(since) >= TAKEN_FOR {
                    Fate::End(format!("a vote decided the challenge of the quote in the checkpoint at {}", posting.seq))
                } else {
                    Fate::Keep
                }))
            }
            Challenged::Ended(id, how) => {
                let since = taken(suspect, (posting.seq, Some(id)), time);
                Ok(Some(if time.saturating_sub(since) >= TAKEN_FOR {
                    Fate::End(format!("challenge {id} of the quote, in the checkpoint at {}, {how}", posting.seq))
                } else {
                    Fate::Keep
                }))
            }
            // The challenge that the watcher sent may be among the ids not yet looked through.
            Challenged::Searching(last) => {
                suspect.progress.challenges_before = Some(last);
                round.busy.insert(posting.seq);
                Ok(Some(Fate::Keep))
            }
            Challenged::No => {
                if let Some(landed) = suspect.progress.landed.take() {
                    if time.saturating_sub(landed) < LANDING_FOR {
                        suspect.progress.landed = Some(landed);
                        round.busy.insert(posting.seq);
                        return Ok(Some(Fate::Keep));
                    }
                    warn!(
                        seq = suspect.seq,
                        market = suspect.market,
                        source = suspect.source,
                        "the watcher's challenge of a false quote has not shown on chain: it is challenged again"
                    );
                    return Ok(None);
                }
                warn!(
                    seq = suspect.seq,
                    market = suspect.market,
                    source = suspect.source,
                    "the challenge of a false quote the chain showed is gone, as a reorganisation undoes it: the quote \
                     is paged and challenged again"
                );
                let progress = &mut suspect.progress;
                (progress.taken_since, progress.challenge, progress.challenges_before) = (None, None, None);
                Ok(None)
            }
        }
    }
}

/// Finds the checkpoint that the store holds over `suspect`, among those that the judge found, `judged`, and the one
/// that the suspect stored as covering it. Stores that checkpoint in the suspect's progress as covering it only when
/// the judge agreed it. Warns once the suspect has stayed uncovered for an hour. Returns the checkpoint over the
/// suspect, agreed or not.
/// Error cases:
/// - The chain cannot be read.
async fn cover(
    chain: &impl AvailabilityChain,
    judged: &Judged,
    round: &mut Round,
    suspect: &mut Suspect,
) -> anyhow::Result<Option<Posting>> {
    let held = suspect.progress.covered;
    // The checkpoint that the suspect stored as covering it is looked at too, even when a day has let the judge's
    // finding of it go.
    let mut candidates = judged.seqs_from(suspect.seq);
    candidates.extend(held.map(|id| id.seq).filter(|seq| *seq >= suspect.seq));
    let posting = round.checkpoints.over(chain, suspect.seq, candidates).await?;
    let covered = posting.map(|posting| posting.id()).filter(|id| judged.agrees(*id));
    if covered != held {
        info!(
            seq = suspect.seq,
            market = suspect.market,
            source = suspect.source,
            covered = ?covered.map(|id| id.seq),
            root = ?covered.map(|id| id.root),
            prefix = ?covered.map(|id| id.prefix),
            rules = suspect.rules_version,
            "the checkpoint that covers a quote outside the watcher's record"
        );
    }
    suspect.progress.covered = covered;
    let uncovered_for = round.observed.1.saturating_sub(suspect.found_at);
    if covered.is_none() && uncovered_for >= UNCOVERED_FOR && !suspect.progress.uncovered_warned {
        warn!(
            seq = suspect.seq,
            market = suspect.market,
            source = suspect.source,
            "no checkpoint the vault holds and the watcher's judge agreed has covered a quote outside the watcher's \
             record for {uncovered_for} s: it cannot be challenged until one does"
        );
        suspect.progress.uncovered_warned = true;
    }
    Ok(posting)
}

/// What a suspect's step may change that the stored file holds. That is its progress, its rule set, its class and its
/// tolerance.
type Judging = (Progress, u64, AssetClass, u16);

/// Returns `suspect`'s `Judging`.
fn judging(suspect: &Suspect) -> Judging {
    (suspect.progress.clone(), suspect.rules_version, suspect.class, suspect.tolerance_bps)
}

/// Marks `suspect` as challenged, decided or with its challenge ended, in the checkpoint at `checkpoint`, as a read at
/// `time` shows it. `id` is the challenge's id, where the read names one. The mark ends the suspect's page, its refusal
/// and any search for the challenge that the watcher sent, because the chain shows the quote's challenge. Returns when
/// the chain first showed the suspect so.
pub(super) fn taken(suspect: &mut Suspect, (checkpoint, id): (u64, Option<u64>), time: u64) -> u64 {
    (suspect.progress.landed, suspect.progress.challenges_before) = (None, None);
    if id.is_some() {
        suspect.progress.challenge = id;
    }
    (suspect.progress.paged, suspect.progress.refused) = (false, false);
    if let Some(since) = suspect.progress.taken_since {
        return since;
    }
    suspect.progress.taken_since = Some(time);
    info!(
        seq = suspect.seq,
        market = suspect.market,
        source = suspect.source,
        checkpoint,
        "the false quote is challenged in the checkpoint"
    );
    time
}

impl Checker {
    /// Counts the watcher's challenge of `suspect` when `shown`, a read of the chain at the agreed block `at`, finds it
    /// after its broadcast went unanswered. The challenge counts when the vote opened it after the count stored before
    /// the watcher's send, and when its challenger is the watcher's account. Another account's challenge may have won
    /// the quote, and is not counted.
    /// Error cases:
    /// - The challenge cannot be read, or the count cannot be stored (`nonces::Unsaved`).
    pub(super) async fn count_shown(
        &mut self,
        chain: &impl AvailabilityChain,
        at: BlockRef,
        suspect: &Suspect,
        shown: Challenged,
    ) -> anyhow::Result<()> {
        let (Challenged::Open(id) | Challenged::Ended(id, _)) = shown else { return Ok(()) };
        let Some(account) = self.challenger.as_ref().map(|account| account.address) else { return Ok(()) };
        if suspect.progress.challenges_before.is_some_and(|before| id > before)
            && challenge::challenger_of(chain, at, self.vote, id).await? == account
        {
            self.count_found(&quoted(suspect))?;
        }
        Ok(())
    }
}

/// Returns `fate`, except for a failed save of the challenger's stored transactions. Such a failure leaves the suspect
/// as it is. The first such failure is stored in `unsaved`, to stop the poll once every suspect is back.
fn sift(fate: anyhow::Result<Fate>, unsaved: &mut Option<anyhow::Error>) -> anyhow::Result<Fate> {
    match fate {
        Err(e) if e.is::<Unsaved>() => {
            unsaved.get_or_insert(e);
            Ok(Fate::Keep)
        }
        fate => fate,
    }
}

/// Returns `suspect` as `fate` leaves it, or `None` once it is let go. A step that failed leaves the suspect stored.
fn settled(suspect: Suspect, fate: anyhow::Result<Fate>) -> Option<Suspect> {
    match fate {
        Ok(Fate::Keep) => Some(suspect),
        Ok(Fate::End(how)) => {
            info!(
                seq = suspect.seq,
                market = suspect.market,
                source = suspect.source,
                rules = suspect.rules_version,
                "a suspect quote settles: {how}"
            );
            None
        }
        Err(e) => {
            warn!(
                seq = suspect.seq,
                market = suspect.market,
                source = suspect.source,
                "a suspect quote's check failed: {e:#}"
            );
            Some(suspect)
        }
    }
}
