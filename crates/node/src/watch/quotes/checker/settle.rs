//! Each suspect's course, a step at every poll: moved onto a new rule set and judged again; its covering checkpoint
//! found and kept, from the poll that finds the suspect, so a posting that leaves the scan is not lost; checked on its
//! published history once that is published; paged once both checks put it outside and the checked copy still holds
//! it; and challenged in its covering checkpoint, once the copy is read again, until the chain shows it challenged or
//! decided for an hour, its checkpoint is past its window, or something else lets it go. A poll reads at most
//! `HISTORIES_PER_POLL` histories, each for at most `HISTORY_WAIT`, and sends at most one challenge's transactions;
//! while a challenge of a checkpoint is open the other suspects it covers wait, since one challenge upheld strikes the
//! checkpoint's epoch whole.

use std::collections::BTreeSet;
use std::time::Duration;

use engine_core::types::Millis;
use tracing::{info, warn};

use crate::custody::BlockRef;
use crate::vote::copy::{Held, held_at};
use crate::vote::decide::held;
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::quotes::alerts;
use crate::watch::quotes::challenge::{self, Challenged, Checkpoints, Opened};
use crate::watch::quotes::check::{self, Rebased, Rules, Second, Suspect};
use crate::watch::quotes::checker::Checker;

/// The most suspects whose published history one poll reads.
const HISTORIES_PER_POLL: usize = 4;
/// How long one read of a suspect's published history is waited for.
const HISTORY_WAIT: Duration = Duration::from_secs(30);
/// How long a suspect stays once a read showed it challenged or decided, in seconds of the agreed block's time, so a
/// reorganisation that undoes its challenge finds it still held.
const TAKEN_FOR: u64 = 3_600;
/// How long a challenge the watcher landed may take to show at the agreed block, in seconds of its time.
const LANDING_FOR: u64 = 600;
/// How long a suspect may stay uncovered before the watcher warns, in seconds of the agreed block's time.
const UNCOVERED_FOR: u64 = 3_600;

/// What becomes of a suspect at a step of its course.
enum Fate {
    Keep,
    /// It is let go, for the reason given.
    End(String),
}

/// What the checked copy holds at a suspect's seq.
enum Copied {
    /// Its command there holds the quote.
    Holds,
    /// The copy is not checked, or has not reached the seq.
    Waits,
    /// Its command there holds no such quote.
    Other,
}

/// One poll's reads and limits.
struct Round {
    observed: (BlockRef, u64),
    checkpoints: Checkpoints,
    histories: usize,
    /// The checkpoints a challenge is open in, or one the watcher landed that a read has yet to show.
    busy: BTreeSet<u64>,
    /// Whether the poll has tried a challenge.
    tried: bool,
    /// The challenger's calls the poll sent.
    sent: u64,
}

impl Checker {
    /// Follows each suspect a step on, at the agreed block `observed`, over the vault's postings `postings` and by
    /// `rules`: first every suspect up to its challenge, so every checkpoint a challenge is open in is known, then the
    /// challenges. A suspect whose step fails is kept, and taken on at the next poll.
    pub(super) async fn settle(
        &mut self,
        chain: &impl AvailabilityChain,
        observed: (BlockRef, u64),
        postings: &[u64],
        rules: &Rules,
    ) {
        let Some(store) = self.store else { return };
        let checkpoints = Checkpoints::at(observed.0, observed.1, store);
        let mut round = Round { observed, checkpoints, histories: 0, busy: BTreeSet::new(), tried: false, sent: 0 };
        let mut stepped = Vec::new();
        for mut suspect in std::mem::take(&mut self.suspects) {
            match self.advance(chain, postings, rules, &mut round, &mut suspect).await {
                Ok(Fate::Keep) => stepped.push(suspect),
                fate => self.suspects.extend(settled(suspect, fate)),
            }
        }
        for mut suspect in stepped {
            let fate = self.challenge(chain, &mut round, &mut suspect).await;
            if let Some(suspect) = settled(suspect, fate) {
                self.suspects.push(suspect);
            }
        }
    }

    /// `suspect`'s step up to its challenge.
    /// Error cases:
    /// - the chain, the history or the copy cannot be read
    async fn advance(
        &self,
        chain: &impl AvailabilityChain,
        postings: &[u64],
        rules: &Rules,
        round: &mut Round,
        suspect: &mut Suspect,
    ) -> anyhow::Result<Fate> {
        let time = round.observed.1;
        // A challenge that stands is judged by the rule set it recorded, so only one that is gone is judged again.
        if (suspect.progress.taken_since.is_some() || suspect.progress.landed.is_some())
            && let Some(fate) = self.follow_taken(chain, round, suspect).await?
        {
            return Ok(fate);
        }
        let rebased = check::rebase(&self.record.lock().expect("the record's lock"), suspect, rules);
        match rebased {
            Rebased::Unchanged => {}
            Rebased::Inside => {
                return Ok(Fate::End(format!(
                    "under rule set {} the quote lies within the watcher's record",
                    rules.version
                )));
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
        cover(chain, postings, round, suspect).await?;
        if suspect.progress.history.is_none() {
            let now_ms = Millis::try_from(time).unwrap_or(Millis::MAX).saturating_mul(1_000);
            if now_ms < suspect.published_at() || round.histories >= HISTORIES_PER_POLL {
                return Ok(Fate::Keep);
            }
            round.histories += 1;
            let Ok(second) =
                tokio::time::timeout(HISTORY_WAIT, check::second(&self.sources, &self.venues, suspect)).await
            else {
                warn!(seq = suspect.seq, market = suspect.market, "the published history did not answer in time");
                return Ok(Fate::Keep);
            };
            match second? {
                Second::Outside(reference) => {
                    suspect.progress.history = Some((reference.lo.to_string(), reference.hi.to_string()));
                }
                Second::Inside(reference) => {
                    let how = format!(
                        "the quote lies within its source's published history, {} to {}",
                        reference.lo, reference.hi
                    );
                    return Ok(Fate::End(how));
                }
                Second::Unjudged(why) => {
                    warn!(
                        seq = suspect.seq,
                        market = suspect.market,
                        source = suspect.source,
                        "a quote outside the watcher's record cannot be checked on published history: {why}"
                    );
                    return Ok(Fate::End(format!("its published history cannot judge it: {why}")));
                }
            }
        }
        let progress = &suspect.progress;
        if progress.taken_since.is_some() || progress.landed.is_some() {
            return Ok(Fate::Keep);
        }
        if !progress.paged {
            match self.copied(suspect)? {
                Copied::Holds => alerts::page(suspect),
                Copied::Waits => return Ok(Fate::Keep),
                Copied::Other => return Ok(Fate::End(other_command(suspect))),
            }
        }
        let Some(covered) = suspect.progress.covered else { return Ok(Fate::Keep) };
        Ok(match round.checkpoints.covering(chain, suspect.seq, [covered]).await? {
            Some(posting) if posting.settled => {
                Fate::End(format!("the checkpoint at {covered} over the false quote is past its window"))
            }
            _ => Fate::Keep,
        })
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
            Some(covered) => round.checkpoints.covering(chain, suspect.seq, [covered]).await?,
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
        match challenge::challenged(chain, at, self.vote, posting.epoch, &suspect.named()).await? {
            Challenged::Open => {
                taken(suspect, posting.seq, time);
                round.busy.insert(posting.seq);
                Ok(Some(Fate::Keep))
            }
            Challenged::Decided => {
                let since = taken(suspect, posting.seq, time);
                Ok(Some(if time.saturating_sub(since) >= TAKEN_FOR {
                    Fate::End(format!("a vote decided the challenge of the quote in the checkpoint at {}", posting.seq))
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
                suspect.progress.taken_since = None;
                Ok(None)
            }
        }
    }

    /// `suspect`'s challenge: none while its checkpoint is busy, the poll has tried one already or it is not yet
    /// paged, and only once the checked copy still holds it.
    /// Error cases:
    /// - the chain or the copy cannot be read, or a call fails
    async fn challenge(
        &self,
        chain: &impl AvailabilityChain,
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
        if round.busy.contains(&covered) {
            return Ok(Fate::Keep);
        }
        let Some(posting) = round.checkpoints.covering(chain, suspect.seq, [covered]).await? else {
            return Ok(Fate::Keep);
        };
        let named = suspect.named();
        match challenge::challenged(chain, at, self.vote, posting.epoch, &named).await? {
            Challenged::Open => {
                taken(suspect, covered, time);
                round.busy.insert(covered);
                return Ok(Fate::Keep);
            }
            Challenged::Decided => {
                taken(suspect, covered, time);
                return Ok(Fate::Keep);
            }
            Challenged::No => {}
        }
        let Some(account) = &self.challenger else { return Ok(Fate::Keep) };
        if std::mem::replace(&mut round.tried, true) {
            return Ok(Fate::Keep);
        }
        match self.copied(suspect)? {
            Copied::Holds => {}
            Copied::Waits => return Ok(Fate::Keep),
            Copied::Other => return Ok(Fate::End(other_command(suspect))),
        }
        match challenge::open(chain, (at, &mut round.sent), (self.vote, account), covered, &named).await? {
            Opened::Landed => {
                suspect.progress.landed = Some(time);
                round.busy.insert(covered);
                let market = crate::metrics::MarketLabel { market: suspect.market };
                self.metrics.challenges.get_or_create(&market).inc();
                info!(
                    seq = suspect.seq,
                    market = suspect.market,
                    source = suspect.source,
                    checkpoint = covered,
                    "the watcher challenged the false quote"
                );
                alerts::end_refusal(suspect, "the watcher's challenge of the false quote landed");
            }
            Opened::Refused { balance, bond } => alerts::refused(suspect, balance, bond),
        }
        Ok(Fate::Keep)
    }

    /// What the checked copy holds at `suspect`'s seq, read as the voters read it.
    /// Error cases:
    /// - the copy cannot be read
    fn copied(&self, suspect: &Suspect) -> anyhow::Result<Copied> {
        Ok(match held_at(&self.copy, suspect.seq)? {
            Held::Unchecked | Held::Lacks(_) => Copied::Waits,
            Held::Command(command, _) if held(&command, &suspect.named()).is_some() => Copied::Holds,
            Held::Command(..) => Copied::Other,
        })
    }
}

/// Finds the checkpoint that covers `suspect` among the one it holds and the vault's postings `postings`, and warns
/// once it has stayed uncovered for an hour.
/// Error cases:
/// - the chain cannot be read
async fn cover(
    chain: &impl AvailabilityChain,
    postings: &[u64],
    round: &mut Round,
    suspect: &mut Suspect,
) -> anyhow::Result<()> {
    let held = suspect.progress.covered;
    let candidates = held.into_iter().chain(postings.iter().copied().filter(|seq| Some(*seq) != held));
    let covered = round.checkpoints.covering(chain, suspect.seq, candidates).await?.map(|posting| posting.seq);
    if covered != held {
        info!(
            seq = suspect.seq,
            market = suspect.market,
            source = suspect.source,
            ?covered,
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
            "no checkpoint the vault holds has covered a quote outside the watcher's record for {uncovered_for} s: it \
             cannot be challenged until one does"
        );
        suspect.progress.uncovered_warned = true;
    }
    Ok(())
}

/// Why a suspect the checked copy no longer holds is let go.
fn other_command(suspect: &Suspect) -> String {
    format!("the checked copy's command {} holds no such quote", suspect.seq)
}

/// Marks `suspect` challenged or decided in the checkpoint at `checkpoint`, as a read at `time` shows it, ending its
/// page and refusal the first time; when the chain first showed it so.
fn taken(suspect: &mut Suspect, checkpoint: u64, time: u64) -> u64 {
    suspect.progress.landed = None;
    if let Some(since) = suspect.progress.taken_since {
        return since;
    }
    suspect.progress.taken_since = Some(time);
    alerts::end(suspect, &format!("the false quote is challenged in the checkpoint at {checkpoint}"));
    time
}

/// `suspect` as `fate` leaves it: kept, or let go with its alerts ended; a step that failed keeps it.
fn settled(mut suspect: Suspect, fate: anyhow::Result<Fate>) -> Option<Suspect> {
    match fate {
        Ok(Fate::Keep) => Some(suspect),
        Ok(Fate::End(how)) => {
            alerts::end(&mut suspect, &how);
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
