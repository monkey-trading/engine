//! Each suspect's course, a step at every poll: moved onto a new rule set and judged again; let go once the checkpoint
//! the store holds over it is past its window, whatever the judge found of it, and covered only by one the judge agreed
//! (`judged`); checked on its published history once that is published (`history`); held to the checked copy at every
//! poll until a challenge takes it, paged once both checks put it outside, and let go once the copy holds another
//! command at its seq (`copied`); and challenged in its covering checkpoint, once the copy is read again and the latest
//! block still holds its rule set and checkpoint (`send`), until the chain shows it challenged, decided or its
//! challenge ended for an hour, or something else lets it go. A check that finds a suspect should end, while the copy
//! cannot yet say its class, is kept and tried again first at every poll until the copy can (`Progress::ends`). A poll
//! sends at most one challenge's transactions, and none while a transaction the challenger signed may still hold its
//! nonce (`nonces`); while a challenge of a checkpoint is open the other suspects it covers wait, since one challenge
//! upheld strikes the checkpoint's epoch whole.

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

/// How long a suspect stays once a read showed it challenged, decided or its challenge ended, in seconds of the agreed
/// block's time, so a reorganisation that undoes its challenge finds it still held.
const TAKEN_FOR: u64 = 3_600;
/// How long a challenge the watcher landed may take to show at the agreed block, in seconds of its time.
pub(super) const LANDING_FOR: u64 = 600;
/// How long a suspect may stay uncovered before the watcher warns, in seconds of the agreed block's time.
const UNCOVERED_FOR: u64 = 3_600;

/// What becomes of a suspect at a step of its course.
pub(super) enum Fate {
    Keep,
    /// It is let go, for the reason given.
    End(String),
}

/// One poll's reads and limits.
pub(super) struct Round {
    pub observed: (BlockRef, u64),
    pub checkpoints: Checkpoints,
    /// The checkpoints a challenge is open in, or one the watcher landed that a read has yet to show.
    pub busy: BTreeSet<u64>,
    /// Whether the poll has tried a challenge.
    pub tried: bool,
    /// The challenger's calls the poll sent.
    pub sent: u64,
    /// The challenge prepared, by its quote, its checkpoint and the most it pays as its bond, which goes out once every
    /// suspect is back.
    pub ready: Option<(Quoted, CheckpointId, U256)>,
    /// The current rule set, every suspect's own once its step has moved it onto it.
    pub rules: Rules,
    /// Whether a transaction the challenger signed may still hold its nonce, so nothing new goes out.
    pub nonce_held: bool,
}

impl Checker {
    /// Follows each suspect a step on, at the agreed block `observed`, by `rules` and over the checkpoints the judge
    /// found, `judged`: first every suspect up to its published history, then the histories due, then every suspect up
    /// to its challenge, so every checkpoint a challenge is open in is known, then the challenges, the one prepared
    /// sent once every suspect is back (`send`), or while a transaction the challenger signed holds its nonce, the kept
    /// transactions seen to (`held`). A suspect whose step fails is kept, and taken on at the next poll. Gives the
    /// poll's reads of the store; none before a read showed the vote judges the vault's store.
    /// Error cases:
    /// - the kept file cannot be written before a challenge is sent
    /// - the challenger's kept transactions cannot be saved (`nonces::Unsaved`), which stops the poll once every
    ///   suspect is back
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
        // A failed save of the kept transactions stops the poll, once every suspect is back as it is.
        let mut unsaved = None;
        // Each suspect keeps its place. Only one whose step kept it goes on to its challenge; one whose step failed waits
        // for the next poll.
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

    /// `suspect`'s step up to its published history: its fate this poll, or none for one that goes on.
    /// Error cases:
    /// - the chain cannot be read
    async fn before_history(
        &mut self,
        chain: &impl AvailabilityChain,
        (rules, judged): (&Rules, &Judged),
        round: &mut Round,
        suspect: &mut Suspect,
    ) -> anyhow::Result<Option<Fate>> {
        // A check that found it should end stands until the copy gives the class it was made under, or another, while
        // the rule set it was made under is current; under another, the first check is made again under the current
        // one, whatever it moved, before anything else.
        if let Some(deferred) = suspect.progress.ends.take() {
            if deferred.rules == rules.version {
                return Ok(Some(self.decided(suspect, rules, deferred.how)?));
            }
            let rechecked = check::recheck(&self.record.lock().expect("the record's lock"), suspect, rules);
            if rechecked == Rebased::Inside {
                let how = format!("under rule set {} the quote lies within the watcher's record", rules.version);
                return Ok(Some(self.decided(suspect, rules, how)?));
            }
        }
        // A challenge that stands is judged by the rule set it recorded, so only one that is gone is judged again.
        if (suspect.progress.taken_since.is_some() || suspect.progress.landed.is_some())
            && let Some(fate) = self.follow_taken(chain, round, suspect).await?
        {
            return Ok(Some(fate));
        }
        let judged_under = suspect.rules_version;
        let rebased = check::rebase(&self.record.lock().expect("the record's lock"), suspect, rules);
        match rebased {
            // A new rule set with the same window and tolerance leaves the quote false. The page is logged again, so
            // its line names the version that a challenge must name.
            Rebased::Unchanged if suspect.progress.paged && suspect.rules_version != judged_under => {
                alerts::page(suspect)
            }
            Rebased::Unchanged => {}
            Rebased::Inside => {
                let how = format!("under rule set {} the quote lies within the watcher's record", rules.version);
                return Ok(Some(self.decided(suspect, rules, how)?));
            }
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
        // The checkpoint the store holds over a quote is the one checkpoint that can take its challenge, so once it is
        // past its window none can, whether the judge agreed it or not.
        if let Some(posting) = cover(chain, judged, round, suspect).await?
            && posting.settled
        {
            return Ok(Some(Fate::End(format!("the checkpoint at {} over the quote is past its window", posting.seq))));
        }
        Ok(None)
    }

    /// `suspect`'s step once its published history puts it outside, up to its challenge: held to the checked copy
    /// unless a challenge has taken it, and paged once the copy, read again, holds it.
    /// Error cases:
    /// - the copy cannot be read
    fn after_history(&mut self, suspect: &mut Suspect, rules: &Rules) -> anyhow::Result<Fate> {
        if suspect.progress.taken_since.is_some() || suspect.progress.landed.is_some() {
            return Ok(Fate::Keep);
        }
        match self.copied(suspect, !suspect.progress.paged, rules)? {
            Copied::Gone(how) => return Ok(Fate::End(how)),
            Copied::Holds if !suspect.progress.paged => alerts::page(suspect),
            Copied::Holds | Copied::Waits | Copied::Reclassed => {}
        }
        Ok(Fate::Keep)
    }

    /// Follows `suspect`, which the chain showed challenged or decided or the watcher's challenge of which landed: its
    /// fate while the challenge stands, and none once the challenge is gone, so it is paged and challenged again.
    /// Error cases:
    /// - the chain cannot be read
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
            // A challenge upheld strikes the checkpoint it was opened in.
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
            // The challenge the watcher sent may be among the ids not yet looked through.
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

/// Finds the checkpoint the store holds over `suspect` among those the judge found, `judged`, and the one it kept as
/// covering it, keeps it in the suspect's progress as covering it only when the judge agreed it, and warns once the
/// suspect has stayed uncovered for an hour. Gives the checkpoint over it, agreed or not.
/// Error cases:
/// - the chain cannot be read
async fn cover(
    chain: &impl AvailabilityChain,
    judged: &Judged,
    round: &mut Round,
    suspect: &mut Suspect,
) -> anyhow::Result<Option<Posting>> {
    let held = suspect.progress.covered;
    // The checkpoint it kept as covering it is looked at too, though a day has let the judge's finding of it go.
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

/// What a suspect's step may change that the kept file holds: its progress, its rule set, its class and its tolerance.
type Judging = (Progress, u64, AssetClass, u16);

/// `suspect`'s `Judging`.
fn judging(suspect: &Suspect) -> Judging {
    (suspect.progress.clone(), suspect.rules_version, suspect.class, suspect.tolerance_bps)
}

/// Marks `suspect` challenged, decided or its challenge ended in the checkpoint at `checkpoint`, by the challenge of id
/// `id` where the read names one, as a read at `time` shows it, which ends its page and refusal and any search for the
/// challenge the watcher sent, since the chain shows the quote's challenge; when the chain first showed it so.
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
    /// Counts the watcher's challenge of `suspect` that `shown`, a read of the chain at the agreed block `at`, finds
    /// where its broadcast went unanswered: a challenge of the quote the vote opened after the count kept before the
    /// watcher sent its own, whose challenger is the watcher's account, as another account's may have won the quote.
    /// Error cases:
    /// - the challenge cannot be read, or the count cannot be kept (`nonces::Unsaved`)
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

/// `fate`, but for a failed save of the challenger's kept transactions, which keeps the suspect as it is and is kept in
/// `unsaved`, the first one only, to stop the poll once every suspect is back.
fn sift(fate: anyhow::Result<Fate>, unsaved: &mut Option<anyhow::Error>) -> anyhow::Result<Fate> {
    match fate {
        Err(e) if e.is::<Unsaved>() => {
            unsaved.get_or_insert(e);
            Ok(Fate::Keep)
        }
        fate => fate,
    }
}

/// `suspect` as `fate` leaves it: kept, or let go; a step that failed keeps it.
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
