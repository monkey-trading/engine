//! Each suspect's course, a step at every poll: moved onto a new rule set and judged again; let go once the checkpoint
//! the store holds over it is past its window, whatever the judge found of it, and covered only by one the judge agreed
//! (`judged`); checked on its published history once that is published (`history`); held to the checked copy at every
//! poll until a challenge takes it, paged once both checks put it outside, and let go once the copy holds another
//! command at its seq (`copied`); and challenged in its covering checkpoint, once the copy is read again and the latest
//! block still holds its rule set and checkpoint, until the chain shows it challenged, decided or its challenge ended
//! for an hour, or something else lets it go. A poll sends at most one challenge's transactions; while a challenge of a
//! checkpoint is open the other suspects it covers wait, since one challenge upheld strikes the checkpoint's epoch
//! whole.

use std::collections::BTreeSet;

use tracing::{info, warn};

use crate::custody::BlockRef;
use crate::vote::chain::VoteChain;
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::quotes::alerts;
use crate::watch::quotes::challenge::{self, Challenged, Checkpoints, Opened, Posting};
use crate::watch::quotes::check::{self, Rebased, Rules, Suspect};
use crate::watch::quotes::checker::Checker;
use crate::watch::quotes::checker::copied::Copied;
use crate::watch::quotes::judged::Judged;

/// How long a suspect stays once a read showed it challenged, decided or its challenge ended, in seconds of the agreed
/// block's time, so a reorganisation that undoes its challenge finds it still held.
const TAKEN_FOR: u64 = 3_600;
/// How long a challenge the watcher landed may take to show at the agreed block, in seconds of its time.
const LANDING_FOR: u64 = 600;
/// How long a suspect may stay uncovered before the watcher warns, in seconds of the agreed block's time.
const UNCOVERED_FOR: u64 = 3_600;

/// What becomes of a suspect at a step of its course.
pub(super) enum Fate {
    Keep,
    /// It is let go, for the reason given.
    End(String),
}

/// One poll's reads and limits.
struct Round {
    observed: (BlockRef, u64),
    checkpoints: Checkpoints,
    /// The checkpoints a challenge is open in, or one the watcher landed that a read has yet to show.
    busy: BTreeSet<u64>,
    /// Whether the poll has tried a challenge.
    tried: bool,
    /// The challenger's calls the poll sent.
    sent: u64,
}

impl Checker {
    /// Follows each suspect a step on, at the agreed block `observed`, by `rules` and over the checkpoints the judge
    /// found, `judged`: first every suspect up to its published history, then the histories due, then every suspect up
    /// to its challenge, so every checkpoint a challenge is open in is known, then the challenges. A suspect whose step
    /// fails is kept, and taken on at the next poll. Gives the poll's reads of the store; none before a read showed the
    /// vote judges the vault's store.
    pub(super) async fn settle(
        &mut self,
        chain: &impl VoteChain,
        observed: (BlockRef, u64),
        (rules, judged): (&Rules, &Judged),
    ) -> Option<Checkpoints> {
        let store = self.store?;
        let checkpoints = Checkpoints::at(observed.0, observed.1, store);
        let mut round = Round { observed, checkpoints, busy: BTreeSet::new(), tried: false, sent: 0 };
        // Each suspect keeps its place. Only one whose step kept it goes on to its challenge; one whose step failed waits
        // for the next poll.
        let (mut kept, mut stepped, mut going, mut places) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (place, mut suspect) in std::mem::take(&mut self.suspects).into_iter().enumerate() {
            match self.before_history(chain, (rules, judged), &mut round, &mut suspect).await {
                Ok(None) => {
                    going.push(suspect);
                    places.push(place);
                }
                Ok(Some(Fate::Keep)) => stepped.push((place, suspect)),
                Ok(Some(fate)) => kept.extend(settled(suspect, Ok(fate)).map(|suspect| (place, suspect))),
                Err(e) => kept.extend(settled(suspect, Err(e)).map(|suspect| (place, suspect))),
            }
        }
        let steps = self.histories(&mut going, observed.1).await;
        for ((place, mut suspect), step) in places.into_iter().zip(going).zip(steps) {
            let fate = match step {
                None => self.after_history(&mut suspect),
                Some(fate) => fate,
            };
            match fate {
                Ok(Fate::Keep) => stepped.push((place, suspect)),
                fate => kept.extend(settled(suspect, fate).map(|suspect| (place, suspect))),
            }
        }
        stepped.sort_by_key(|(place, _)| *place);
        for (place, mut suspect) in stepped {
            let fate = self.challenge(chain, &mut round, &mut suspect).await;
            kept.extend(settled(suspect, fate).map(|suspect| (place, suspect)));
        }
        kept.sort_by_key(|(place, _)| *place);
        self.suspects = kept.into_iter().map(|(_, suspect)| suspect).collect();
        self.forget_reads();
        Some(round.checkpoints)
    }

    /// `suspect`'s step up to its published history: its fate this poll, or none for one that goes on.
    /// Error cases:
    /// - the chain cannot be read
    async fn before_history(
        &self,
        chain: &impl AvailabilityChain,
        (rules, judged): (&Rules, &Judged),
        round: &mut Round,
        suspect: &mut Suspect,
    ) -> anyhow::Result<Option<Fate>> {
        // A challenge that stands is judged by the rule set it recorded, so only one that is gone is judged again.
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
                return Ok(Some(Fate::End(how)));
            }
            Rebased::Moved => info!(
                seq = suspect.seq,
                market = suspect.market,
                source = suspect.source,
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
    fn after_history(&mut self, suspect: &mut Suspect) -> anyhow::Result<Fate> {
        if suspect.progress.taken_since.is_some() || suspect.progress.landed.is_some() {
            return Ok(Fate::Keep);
        }
        match self.copied(suspect, !suspect.progress.paged)? {
            Copied::Other => return Ok(Fate::End(other_command(suspect))),
            Copied::Holds if !suspect.progress.paged => alerts::page(suspect),
            Copied::Holds | Copied::Waits => {}
        }
        Ok(Fate::Keep)
    }

    /// Follows `suspect`, which the chain showed challenged or decided or the watcher's challenge of which landed: its
    /// fate while the challenge stands, and none once the challenge is gone, so it is paged and challenged again.
    /// Error cases:
    /// - the chain cannot be read
    async fn follow_taken(
        &self,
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
        let known = suspect.progress.challenge;
        match challenge::challenged(chain, at, self.vote, (posting.epoch, &suspect.named()), known).await? {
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
                (suspect.progress.taken_since, suspect.progress.challenge) = (None, None);
                Ok(None)
            }
        }
    }

    /// `suspect`'s challenge: none while its checkpoint is busy, the poll has tried one already or it is not yet
    /// paged, and only once the checked copy still holds it. One that went out is counted, whether or not it is known to
    /// have landed.
    /// Error cases:
    /// - the chain or the copy cannot be read, or a call fails
    async fn challenge(
        &mut self,
        chain: &impl VoteChain,
        round: &mut Round,
        suspect: &mut Suspect,
    ) -> anyhow::Result<Fate> {
        let (at, time) = round.observed;
        let progress = &suspect.progress;
        let (true, Some(_), None, None, Some(covered)) =
            (progress.paged, &progress.history, progress.taken_since, progress.landed, progress.covered)
        else {
            return Ok(Fate::Keep);
        };
        let seq = covered.seq;
        if round.busy.contains(&seq) {
            return Ok(Fate::Keep);
        }
        let Some(posting) = round.checkpoints.named(chain, suspect.seq, covered).await? else {
            return Ok(Fate::Keep);
        };
        let named = suspect.named();
        match challenge::challenged(chain, at, self.vote, (posting.epoch, &named), suspect.progress.challenge).await? {
            Challenged::Open(id) => {
                taken(suspect, (seq, Some(id)), time);
                round.busy.insert(seq);
                return Ok(Fate::Keep);
            }
            Challenged::Decided => {
                taken(suspect, (seq, None), time);
                return Ok(Fate::Keep);
            }
            Challenged::Ended(id, _) => {
                taken(suspect, (seq, Some(id)), time);
                return Ok(Fate::Keep);
            }
            Challenged::No => {}
        }
        if self.challenger.is_none() || std::mem::replace(&mut round.tried, true) {
            return Ok(Fate::Keep);
        }
        match self.copied(suspect, true)? {
            Copied::Holds => {}
            Copied::Waits => return Ok(Fate::Keep),
            Copied::Other => return Ok(Fate::End(other_command(suspect))),
        }
        let Some(account) = &self.challenger else { return Ok(Fate::Keep) };
        let judged_by = (covered, suspect.rules_version);
        let opened = challenge::open(chain, (at, &mut round.sent), (self.vote, account), judged_by, &named).await?;
        match &opened {
            Opened::Landed | Opened::Sent(_) => {
                // One whose landing is not known waits to show as one that landed does, rather than going out again.
                suspect.progress.landed = Some(time);
                suspect.progress.refused = false;
                round.busy.insert(seq);
                self.metrics.challenges.get_or_create(&crate::metrics::MarketLabel { market: suspect.market }).inc();
                let (quote, market, source) = (suspect.seq, suspect.market, &suspect.source);
                match &opened {
                    Opened::Sent(why) => warn!(
                        seq = quote,
                        market,
                        source,
                        checkpoint = seq,
                        "the watcher's challenge of the false quote went out, and whether it landed is not known: {why}"
                    ),
                    _ => info!(seq = quote, market, source, checkpoint = seq, "the watcher challenged the false quote"),
                }
            }
            Opened::Refused { balance, bond } => self.alerts.refused(suspect, *balance, *bond),
            Opened::Changed(why) => info!(
                seq = suspect.seq,
                market = suspect.market,
                source = suspect.source,
                checkpoint = seq,
                "the watcher's challenge of the false quote is not sent: {why}; the quote is judged again at the next poll"
            ),
        }
        Ok(Fate::Keep)
    }
}

/// Finds the checkpoint the store holds over `suspect` among those the judge found, `judged`, keeps it in the
/// suspect's progress as covering it only when the judge agreed it, and warns once the suspect has stayed uncovered for
/// an hour. Gives the checkpoint over it, agreed or not.
/// Error cases:
/// - the chain cannot be read
async fn cover(
    chain: &impl AvailabilityChain,
    judged: &Judged,
    round: &mut Round,
    suspect: &mut Suspect,
) -> anyhow::Result<Option<Posting>> {
    let held = suspect.progress.covered;
    let posting = round.checkpoints.over(chain, suspect.seq, judged.seqs_from(suspect.seq)).await?;
    let covered = posting.map(|posting| posting.id()).filter(|id| judged.agrees(*id));
    if covered != held {
        info!(
            seq = suspect.seq,
            market = suspect.market,
            source = suspect.source,
            covered = ?covered.map(|id| id.seq),
            root = ?covered.map(|id| id.root),
            prefix = ?covered.map(|id| id.prefix),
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

/// Why a suspect the checked copy no longer holds is let go.
fn other_command(suspect: &Suspect) -> String {
    format!("the checked copy's command {} holds no such quote", suspect.seq)
}

/// Marks `suspect` challenged, decided or its challenge ended in the checkpoint at `checkpoint`, by the challenge of id
/// `id` where the read names one, as a read at `time` shows it, which ends its page and refusal; when the chain first
/// showed it so.
fn taken(suspect: &mut Suspect, (checkpoint, id): (u64, Option<u64>), time: u64) -> u64 {
    suspect.progress.landed = None;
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

/// `suspect` as `fate` leaves it: kept, or let go; a step that failed keeps it.
fn settled(suspect: Suspect, fate: anyhow::Result<Fate>) -> Option<Suspect> {
    match fate {
        Ok(Fate::Keep) => Some(suspect),
        Ok(Fate::End(how)) => {
            info!(
                seq = suspect.seq,
                market = suspect.market,
                source = suspect.source,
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
