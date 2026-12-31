//! This module sends a suspect's challenge in two steps.
//!
//! # The challenge step
//!
//! At the challenge step of a suspect's course, the checker approves the bond and reads the latest block. It sends
//! nothing unless the latest block still holds the rule set that judged the quote, with the same window and tolerance.
//! The latest block must also hold the same checkpoint, and a bond no higher than the one read. The challenge names
//! that rule set and that bond, and the vote holds the challenge to them. The
//! checker stores the vote's count of challenges at the latest block in the suspect's progress. A poll tries at most
//! one challenge.
//!
//! # The send
//!
//! Once every suspect is back in the check, the checker saves the stored file and sends the challenge. A restart that
//! loses what happened to the challenge finds it among the challenges after the stored count. Each poll looks through
//! one run of them. Nothing is sent until the run has reached the vote's count (`Challenged::Searching`).
//!
//! What a challenge counts depends on how it went:
//!
//! - A challenge that went out is counted, whether it landed or its landing is not known.
//! - A challenge that the chain mined and reverted counts nothing, and its stored count is cleared. So does a
//!   challenge that the providers or the estimate rejected.
//! - A challenge whose broadcast no provider took, while not every provider rejected it, leaves its stored count in
//!   place. A provider that did not answer may hold it all the same. It is counted once its receipt or a search shows
//!   it (`held`).
//!
//! While a transaction that the challenger signed may still hold its nonce, nothing new goes out (`nonces`, `held`),
//! whatever the reads of the vote show. That transaction may be a challenge or an approval. It may also be a transfer
//! of nothing, sent in a challenge's place or to fill a gap below the stored nonces.
//!
//! A later suspect's step can find another challenge open in the checkpoint of a challenge already prepared. The
//! prepared challenge is then not sent.
//!
//! # Refusals
//!
//! Every refusal is withdrawn as the poll starts. Only a refusal that the poll reads keeps
//! `watch_quote_challenge_refused` raised. These refusals count:
//!
//! - the estimate's rejection of the challenge;
//! - the providers' rejection of the challenge, or of the approval sent for it;
//! - the providers' rejection of a stored challenge sent again, while the chain shows its quote untaken.
//!
//! The providers' rejection of a stored approval or transfer is only logged. A rejected estimate is not paged when the
//! latest block explains the rejection. The latest block explains it when it holds another rule set or checkpoint, or
//! a bond above the one read. Each log line names what the next poll does.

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
    /// Runs `suspect`'s challenge step. A challenge that this step prepares is sent after the step (`send`). The step
    /// prepares nothing while the suspect is not yet paged, or while its checkpoint is busy. It also prepares nothing
    /// while a transaction that the challenger signed may still hold its nonce, or once the poll has tried a challenge.
    /// It prepares a challenge only once the checked copy, read again, still holds the quote.
    /// Error cases:
    /// - The chain or the copy cannot be read, or the approval fails.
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
            // The challenge that the watcher sent may be among the ids not yet looked through, open in the checkpoint.
            // It is not sent again meanwhile.
            Challenged::Searching(last) => {
                suspect.progress.challenges_before = Some(last);
                round.busy.insert(seq);
                return Ok(Fate::Keep);
            }
            // A search that has looked through every id that the vote counts finds that the challenge sent is gone.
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
        let now_ms = self.clock.now_ms();
        let mut keeper = Keeper { nonces: &mut self.nonces, quote: quoted(suspect), time, now_ms };
        let judged_by = (covered, &*suspect);
        match challenge::prepare(chain, (at, &mut round.sent), (self.vote, account, &mut keeper), judged_by).await? {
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

    /// Sends the challenge that this poll prepared, of the suspect of `quote`, in the checkpoint `covered`, paying at
    /// most `bond`. It first saves the stored file, so that the file holds the count stored before the challenge.
    ///
    /// A later suspect's step can find another challenge open in the same checkpoint after this challenge was
    /// prepared. The checkpoint is then busy, and the challenge is not sent. Its search cursor is cleared, because
    /// nothing went out to look for.
    /// Error cases:
    /// - The stored file cannot be written.
    /// - The challenge cannot be stored (`nonces::Unsaved`).
    pub(super) async fn send(
        &mut self,
        chain: &impl VoteChain,
        round: &mut Round,
        (quote, covered, bond): (Quoted, CheckpointId, U256),
    ) -> anyhow::Result<()> {
        if round.busy.contains(&covered.seq) {
            if let Some(suspect) = self.suspects.get_mut(&quote) {
                suspect.progress.challenges_before = None;
                self.dirty = true;
                info!(
                    seq = suspect.seq,
                    market = suspect.market,
                    source = suspect.source,
                    checkpoint = covered.seq,
                    rules = suspect.rules_version,
                    "the watcher's challenge of the false quote is not sent: another challenge in its checkpoint is \
                     open; the quote waits until that challenge ends"
                );
            }
            return Ok(());
        }
        self.save()?;
        let (at, time) = round.observed;
        let now_ms = self.clock.now_ms();
        let Self { suspects, challenger, vote, metrics, dirty, alerts, nonces, .. } = self;
        let (Some(account), Some(suspect)) = (challenger.as_ref(), suspects.get_mut(&quote)) else { return Ok(()) };
        let checkpoint = covered.seq;
        let mut keeper = Keeper { nonces, quote, time, now_ms };
        let judged_by = (covered, &*suspect, bond);
        let opened =
            challenge::send_challenge(chain, (at, &mut round.sent), (*vote, account, &mut keeper), judged_by).await;
        *dirty = true;
        let (seq, market, source) = (suspect.seq, suspect.market, &suspect.source);
        match opened {
            Ok(Opened::Landed | Opened::Sent(_)) => {
                // A challenge whose landing is not known waits to show, in the same way as one that landed, rather
                // than going out again.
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
            // A broadcast that every provider rejected went nowhere. The refusal is paged with its reason.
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
            // A provider may hold a broadcast that it did not answer. The challenge is therefore looked for before it
            // goes out again.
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
