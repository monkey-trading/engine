//! A suspect's challenge, in two steps. At the challenge step of its course, the bond is approved and the latest block
//! read, so nothing is sent unless it still holds the rule set and checkpoint that judged the quote, and the vote's
//! count of challenges there is kept in the suspect's progress. Once every suspect is back in the check, the kept file
//! is saved and the challenge sent: a restart that loses what became of it finds it among the challenges after that
//! count, a run of them a poll, sending nothing until the run has reached the vote's count (`Challenged::Searching`).
//! One that went out is counted, landed or with its landing not known; one the chain mined and reverted, or refused
//! before its broadcast, counts nothing, and its count is let go; one whose broadcast failed, which a provider may
//! have taken all the same, keeps its count. A suspect whose challenge waits before it is prepared, its checkpoint busy,
//! gone or uncovered, its challenge looked for, or the copy not read, is not refused: only a refusal the poll read
//! keeps `watch_quote_challenge_refused` raised.

use tracing::{info, warn};

use crate::metrics::MarketLabel;
use crate::vote::chain::VoteChain;
use crate::watch::quotes::challenge::{self, Challenged, Opened, Prepared};
use crate::watch::quotes::check::Suspect;
use crate::watch::quotes::checker::Checker;
use crate::watch::quotes::checker::copied::Copied;
use crate::watch::quotes::checker::settle::{Fate, Round, taken};
use crate::watch::quotes::checker::suspects::{Quoted, quoted};

impl Checker {
    /// `suspect`'s challenge step: none while its checkpoint is busy, the poll has tried one already or it is not yet
    /// paged, and only once the checked copy still holds it; a challenge prepared is sent after the step (`send`).
    /// Error cases:
    /// - the chain or the copy cannot be read, or the approval fails
    pub(super) async fn challenge(
        &mut self,
        chain: &impl VoteChain,
        round: &mut Round,
        suspect: &mut Suspect,
    ) -> anyhow::Result<Fate> {
        let (at, time) = round.observed;
        let progress = &suspect.progress;
        let (true, Some(_), None, None) = (progress.paged, &progress.history, progress.taken_since, progress.landed)
        else {
            return Ok(Fate::Keep);
        };
        let Some(covered) = progress.covered else { return Ok(waits(suspect)) };
        let seq = covered.seq;
        if round.busy.contains(&seq) {
            return Ok(waits(suspect));
        }
        let Some(posting) = round.checkpoints.named(chain, suspect.seq, covered).await? else {
            return Ok(waits(suspect));
        };
        let named = suspect.named();
        let ids = (suspect.progress.challenge, suspect.progress.challenges_before);
        match challenge::challenged(chain, at, self.vote, (posting.epoch, &named), ids).await? {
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
            // The challenge the watcher sent may be among the ids not yet looked through: none goes out meanwhile.
            Challenged::Searching(last) => {
                suspect.progress.challenges_before = Some(last);
                return Ok(waits(suspect));
            }
            Challenged::No => {}
        }
        if self.challenger.is_none() || std::mem::replace(&mut round.tried, true) {
            return Ok(Fate::Keep);
        }
        match self.copied(suspect, true, &round.rules)? {
            Copied::Holds => {}
            Copied::Waits | Copied::Reclassed => return Ok(waits(suspect)),
            Copied::Gone(how) => return Ok(Fate::End(how)),
        }
        let Some(account) = &self.challenger else { return Ok(Fate::Keep) };
        let judged_by = (covered, suspect.rules_version);
        match challenge::prepare(chain, (at, &mut round.sent), (self.vote, account), judged_by, &named).await? {
            Prepared::Ready { challenges } => {
                suspect.progress.challenges_before = Some(challenges);
                round.ready = Some((quoted(suspect), seq));
            }
            Prepared::Refused { balance, bond } => self.alerts.refused(suspect, balance, bond),
            Prepared::Changed(why) => info!(
                seq = suspect.seq,
                market = suspect.market,
                source = suspect.source,
                checkpoint = seq,
                "the watcher's challenge of the false quote is not sent: {why}; the quote is judged again at the next \
                 poll"
            ),
        }
        Ok(Fate::Keep)
    }

    /// Sends the challenge prepared at this poll of the suspect of `quote` in the checkpoint at `checkpoint`, once the
    /// kept file holds the count kept before it.
    /// Error cases:
    /// - the kept file cannot be written
    pub(super) async fn send(
        &mut self,
        chain: &impl VoteChain,
        round: &mut Round,
        (quote, checkpoint): (Quoted, u64),
    ) -> anyhow::Result<()> {
        self.save()?;
        let (at, time) = round.observed;
        let Self { suspects, challenger, vote, metrics, dirty, .. } = self;
        let (Some(account), Some(suspect)) = (challenger.as_ref(), suspects.get_mut(&quote)) else { return Ok(()) };
        let named = suspect.named();
        let opened =
            challenge::send_challenge(chain, (at, &mut round.sent), (*vote, account), checkpoint, &named).await;
        *dirty = true;
        let (seq, market, source) = (suspect.seq, suspect.market, &suspect.source);
        match opened {
            Ok(Opened::Landed | Opened::Sent(_)) => {
                // One whose landing is not known waits to show as one that landed does, rather than going out again.
                suspect.progress.landed = Some(time);
                suspect.progress.refused = false;
                round.busy.insert(checkpoint);
                metrics.challenges.get_or_create(&MarketLabel { market }).inc();
                match &opened {
                    Ok(Opened::Sent(why)) => warn!(
                        seq,
                        market,
                        source,
                        checkpoint,
                        "the watcher's challenge of the false quote went out, and whether it landed is not known: {why}"
                    ),
                    _ => info!(seq, market, source, checkpoint, "the watcher challenged the false quote"),
                }
            }
            Ok(Opened::Reverted(why)) => {
                suspect.progress.challenges_before = None;
                warn!(
                    seq,
                    market,
                    source,
                    checkpoint,
                    "the watcher's challenge of the false quote reverted, so no challenge was opened: {why}"
                );
            }
            // A provider may have taken a broadcast it did not answer: the challenge is looked for before another.
            Ok(Opened::Unbroadcast(why)) => warn!(
                seq,
                market,
                source,
                checkpoint,
                "the watcher's challenge of the false quote may not have gone out, and is looked for on chain before \
                 another is sent: {why}"
            ),
            Err(e) => {
                suspect.progress.challenges_before = None;
                warn!(
                    seq,
                    market, source, checkpoint, "the watcher's challenge of the false quote did not go out: {e:#}"
                );
            }
        }
        Ok(())
    }
}

/// `suspect`, whose challenge waits before it is prepared, kept with no refusal standing: only a refusal read at the
/// poll keeps the warning raised.
fn waits(suspect: &mut Suspect) -> Fate {
    suspect.progress.refused = false;
    Fate::Keep
}
