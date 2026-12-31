//! A suspect's challenge, in two steps. At the challenge step of its course, the bond is approved and the latest block
//! read, so nothing is sent unless it still holds the rule set and checkpoint that judged the quote and a bond no
//! higher than the one read, which the challenge names with that rule set and the vote holds it to, and the vote's
//! count of challenges there is kept in the suspect's progress. Once every suspect is back in the check, the kept file
//! is saved and the challenge sent: a restart that loses what became of it finds it among the challenges after that
//! count, a run of them a poll, sending nothing until the run has reached the vote's count (`Challenged::Searching`).
//! One that went out is counted, landed or with its landing not known; one the chain mined and reverted, or the
//! providers or the estimate refused, counts nothing, and its count is let go; one whose broadcast no provider took and
//! not every provider refused, which one that did not answer may hold all the same, keeps its count, and is counted
//! once its receipt or a search shows it (`held`). While a transaction the challenger signed, a challenge or an
//! approval, may still hold its nonce, nothing new goes out (`nonces`, `held`), whatever the reads of the vote show.
//! Every refusal is withdrawn as the poll starts, and only one the poll reads, the estimate's or the providers' of the
//! challenge, its approval or a kept transaction sent again, keeps `watch_quote_challenge_refused` raised.
//!
//! A refused estimate is not paged when the latest block explains the refusal. The latest block explains it when it
//! holds another rule set or checkpoint, or a bond above the one read. Each log line names what the next poll does.

use alloy::primitives::U256;
use tracing::{info, warn};

use crate::metrics::MarketLabel;
use crate::vote::chain::VoteChain;
use crate::watch::quotes::alerts::Refusal;
use crate::watch::quotes::challenge::{self, Challenged, Keeper, Opened, Prepared};
use crate::watch::quotes::check::Suspect;
use crate::watch::quotes::checker::Checker;
use crate::watch::quotes::checker::copied::Copied;
use crate::watch::quotes::checker::settle::{Fate, Round, taken};
use crate::watch::quotes::checker::suspects::{Quoted, quoted};
use crate::watch::quotes::judged::CheckpointId;
use crate::watch::quotes::nonces::Unsaved;

impl Checker {
    /// `suspect`'s challenge step: none while its checkpoint is busy, a transaction the challenger signed may still
    /// hold its nonce, the poll has tried one already or it is not yet paged, and only once the checked copy still
    /// holds it; a challenge prepared is sent after the step (`send`).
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
        let Some(covered) = progress.covered else { return Ok(Fate::Keep) };
        let seq = covered.seq;
        if round.busy.contains(&seq) {
            return Ok(Fate::Keep);
        }
        let Some(posting) = round.checkpoints.named(chain, suspect.seq, covered).await? else {
            return Ok(Fate::Keep);
        };
        let named = suspect.named();
        let ids = (suspect.progress.challenge, suspect.progress.challenges_before);
        let shown = challenge::challenged(chain, at, self.vote, (posting.epoch, &named), ids).await?;
        self.count_shown(chain, at, suspect, shown).await?;
        match shown {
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
            // The challenge the watcher sent may be among the ids not yet looked through, open in the checkpoint: it is
            // not sent again meanwhile.
            Challenged::Searching(last) => {
                suspect.progress.challenges_before = Some(last);
                round.busy.insert(seq);
                return Ok(Fate::Keep);
            }
            // A search that has looked through every id the vote counts finds the challenge sent gone.
            Challenged::No => suspect.progress.challenges_before = None,
        }
        if self.challenger.is_none() || round.nonce_held || std::mem::replace(&mut round.tried, true) {
            return Ok(Fate::Keep);
        }
        match self.copied(suspect, true, &round.rules)? {
            Copied::Holds => {}
            Copied::Waits | Copied::Reclassed => return Ok(Fate::Keep),
            Copied::Gone(how) => return Ok(Fate::End(how)),
        }
        let Some(account) = &self.challenger else { return Ok(Fate::Keep) };
        let judged_by = (covered, suspect.rules_version);
        let now_ms = self.clock.now_ms();
        let mut keeper = Keeper { nonces: &mut self.nonces, quote: quoted(suspect), time, now_ms };
        match challenge::prepare(chain, (at, &mut round.sent), (self.vote, account, &mut keeper), judged_by, &named)
            .await?
        {
            Prepared::Ready { challenges, bond } => {
                suspect.progress.challenges_before = Some(challenges);
                round.ready = Some((quoted(suspect), covered, bond));
            }
            Prepared::Refused { balance, bond } => self.alerts.refused(suspect, Refusal::Funds { balance, bond }),
            Prepared::ApprovalRefused(why) => {
                warn!(
                    seq = suspect.seq,
                    market = suspect.market,
                    source = suspect.source,
                    checkpoint = seq,
                    "the providers refused the watcher's approval of the bond for its challenge of the false quote: \
                     {why}"
                );
                self.alerts.refused(suspect, Refusal::Broadcast(why));
            }
            Prepared::Changed(unheld) => info!(
                seq = suspect.seq,
                market = suspect.market,
                source = suspect.source,
                checkpoint = seq,
                rules = suspect.rules_version,
                "the watcher's challenge of the false quote is not sent: {unheld}; {}",
                unheld.next_poll()
            ),
        }
        Ok(Fate::Keep)
    }

    /// Sends the challenge prepared at this poll of the suspect of `quote` in the checkpoint `covered`, paying at most
    /// `bond`, once the kept file holds the count kept before it.
    /// Error cases:
    /// - the kept file cannot be written, or the challenge cannot be kept (`nonces::Unsaved`)
    pub(super) async fn send(
        &mut self,
        chain: &impl VoteChain,
        round: &mut Round,
        (quote, covered, bond): (Quoted, CheckpointId, U256),
    ) -> anyhow::Result<()> {
        self.save()?;
        let (at, time) = round.observed;
        let now_ms = self.clock.now_ms();
        let Self { suspects, challenger, vote, metrics, dirty, alerts, nonces, .. } = self;
        let (Some(account), Some(suspect)) = (challenger.as_ref(), suspects.get_mut(&quote)) else { return Ok(()) };
        let (named, judged_by, checkpoint) = (suspect.named(), (covered, suspect.rules_version, bond), covered.seq);
        let mut keeper = Keeper { nonces, quote, time, now_ms };
        let opened =
            challenge::send_challenge(chain, (at, &mut round.sent), (*vote, account, &mut keeper), judged_by, &named)
                .await;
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
            Ok(Opened::Reverted { why, unheld }) => {
                suspect.progress.challenges_before = None;
                let next = match unheld {
                    Some(unheld) => format!(", as {unheld}; {}", unheld.next_poll()),
                    None => "; the next poll tries the challenge again".to_owned(),
                };
                warn!(
                    seq,
                    market,
                    source,
                    checkpoint,
                    rules = suspect.rules_version,
                    "the watcher's challenge of the false quote reverted, so no challenge was opened: {why}{next}"
                );
            }
            // A broadcast a provider refused went nowhere: the refusal is paged with its reason.
            Ok(Opened::Refused(why)) => {
                suspect.progress.challenges_before = None;
                warn!(
                    seq,
                    market,
                    source,
                    checkpoint,
                    "the providers refused the watcher's challenge of the false quote: {why}"
                );
                alerts.refused(suspect, Refusal::Broadcast(why));
            }
            // A provider may hold a broadcast it did not answer: the challenge is looked for before it goes again.
            Ok(Opened::Unbroadcast(why)) => warn!(
                seq,
                market,
                source,
                checkpoint,
                "the watcher's challenge of the false quote may not have gone out, and is looked for on chain before \
                 it is sent again: {why}"
            ),
            Err(e) if e.is::<Unsaved>() => return Err(e),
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
