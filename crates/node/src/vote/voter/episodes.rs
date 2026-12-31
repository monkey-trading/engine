//! The voter's alerts and when it stops following a challenge: Warning `vote_failed` for each step that fails, ended
//! when it next succeeds or the challenge needs nothing more; Warning `vote_abstained` once for each challenge the voter
//! cannot read the venue of, ended when it reads it after all or the challenge needs nothing more; Critical
//! `vote_unrevealed` for each commitment whose reveal has not landed with less than a quarter of its window left, from
//! the deadline kept as the commitment landed, counted from the last block time read, or the host's clock before one,
//! so it pages while the chain does not read and across a restart; and the line each decision is logged as. The alert
//! router resumes an episode an earlier run left open, so each episode is ended by what ends it whether or not this run
//! raised it: a step's first success in this run, the end of a challenge, a reveal that lands or a window that closes.
//! An end with no episode open pages nothing.

use std::time::{SystemTime, UNIX_EPOCH};

use tracing::{debug, error, info, warn};

use crate::vote::decide::Decision;
use crate::vote::voter::Voter;
use crate::watch::nonces::sender::Held;

/// What a `vote_failed` names as failing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Step {
    Read,
    Copy,
    Decide,
    Commit,
    Reveal,
    Resolve,
    Close,
    Settle,
    Claim,
    Payout,
}

impl Step {
    /// The steps a `vote_failed` of a challenge names.
    pub(super) const OF_A_CHALLENGE: [Step; 8] =
        [Step::Read, Step::Decide, Step::Commit, Step::Reveal, Step::Resolve, Step::Close, Step::Settle, Step::Claim];

    /// The step's name in alerts and logs.
    pub(super) fn name(self) -> &'static str {
        match self {
            Step::Read => "read",
            Step::Copy => "copy",
            Step::Decide => "decide",
            Step::Commit => "commit",
            Step::Reveal => "reveal",
            Step::Resolve => "resolve",
            Step::Close => "close",
            Step::Settle => "settle",
            Step::Claim => "claim",
            Step::Payout => "payout",
        }
    }
}

impl<C> Voter<C> {
    /// The chain the voter reads, for a test that inspects it.
    #[cfg(test)]
    pub(crate) fn chain(&self) -> &C {
        &self.chain
    }

    /// The chain, for a test that opens the voter again over it, as after a restart.
    #[cfg(test)]
    pub(crate) fn into_chain(self) -> C {
        self.chain
    }

    /// Pages Critical `vote_unrevealed` for each commitment unrevealed with less than a quarter of its reveal window
    /// left, by the last block time read and the time since, or, before the chain has read in this run, by the host's
    /// clock: the voter runs outside the enclave, and the page is an alert, never an input to the vote.
    pub(super) fn page_unrevealed(&mut self) {
        let now = match self.clock {
            Some((time, read)) => time.saturating_add(read.elapsed().as_secs()),
            None => SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs()),
        };
        for (&id, due) in &self.state.unrevealed {
            let left = due.ends.saturating_sub(now);
            if now >= due.pages_from {
                error!(
                    alert = "vote_unrevealed",
                    challenge = id,
                    "the voter's reveal in challenge {id} has not landed with {left} s of the reveal window left: an \
                     unrevealed commitment loses 1% of its counted weight"
                );
            }
        }
    }

    /// Ends the unrevealed watch of challenge `id`, revealed, or `missed` with its reveal window closed, and its
    /// `vote_unrevealed` episode, whichever run raised it.
    pub(super) fn close_unrevealed(&mut self, id: u64, missed: bool) {
        self.state.unrevealed.remove(&id);
        if missed {
            error!(challenge = id, "challenge {id}'s reveal window closed before the voter revealed: it loses 1%");
        }
        let how = if missed { "closed unrevealed" } else { "the reveal landed" };
        info!(alert_resolved = "vote_unrevealed", challenge = id, "challenge {id}'s commitment: {how}");
    }

    /// Warns `vote_abstained` for challenge `id`, whose venue the voter cannot read, for `reason`.
    pub(super) fn abstained(&self, id: u64, reason: &str) {
        warn!(
            alert = "vote_abstained",
            challenge = id,
            "the voter abstains in challenge {id}, committing nothing, as it cannot read the quote's venue: {reason}"
        );
    }

    /// Stops following challenge `id`, which needs nothing more of the voter, ending each of its episodes, whichever
    /// run raised it.
    pub(super) fn finish(&mut self, id: u64) {
        self.state.tracked.remove(&id);
        self.refusals.remove(&id);
        self.settling.remove(&id);
        self.failing.retain(|(of, _)| *of != Some(id));
        self.healthy.retain(|(of, _)| *of != Some(id));
        self.state.unrevealed.remove(&id);
        info!(alert_resolved = "vote_unrevealed", challenge = id, "challenge {id} needs nothing more of the voter");
        info!(alert_resolved = "vote_abstained", challenge = id, "challenge {id} needs nothing more of the voter");
        for step in Step::OF_A_CHALLENGE {
            let step = step.name();
            info!(
                alert_resolved = "vote_failed",
                challenge = id,
                step,
                "challenge {id} needs nothing more of the voter"
            );
        }
        debug!(challenge = id, "the voter stops following the challenge");
    }

    /// Warns `vote_failed` for `step`, of challenge `id` when it names one. A send held back (`Held`) warns nothing.
    pub(super) fn failed(&mut self, id: Option<u64>, step: Step, e: &anyhow::Error) {
        // A send held back while a transaction the voter signed may still be pending is tried again at a later poll.
        if e.is::<Held>() {
            return debug!(challenge = ?id, step = step.name(), "the voter's {} waits: {e:#}", step.name());
        }
        self.healthy.remove(&(id, step));
        self.failing.insert((id, step));
        let step = step.name();
        match id {
            Some(id) => {
                warn!(alert = "vote_failed", challenge = id, step, "the voter's {step} of challenge {id} failed: {e:#}")
            }
            None => warn!(alert = "vote_failed", step, "the voter's {step} failed: {e:#}"),
        }
    }

    /// Ends `step`'s `vote_failed` episode as it first succeeds in this run, and as it next succeeds after it fails.
    pub(super) fn succeeded(&mut self, id: Option<u64>, step: Step) {
        if !self.failing.remove(&(id, step)) && !self.healthy.insert((id, step)) {
            return;
        }
        self.healthy.insert((id, step));
        let step = step.name();
        match id {
            Some(id) => info!(
                alert_resolved = "vote_failed",
                challenge = id,
                step,
                "the voter's {step} of challenge {id} succeeded"
            ),
            None => info!(alert_resolved = "vote_failed", step, "the voter's {step} succeeded"),
        }
    }
}

/// Logs `decision`, one line naming what it rests on.
pub(super) fn show(decision: &Decision) {
    let Decision {
        challenge,
        quote,
        class,
        rules_version,
        window_secs,
        tolerance_bps,
        reference,
        outside_bps,
        answer,
        reason,
        abstained,
    } = decision;
    info!(
        challenge,
        seq = quote.seq,
        market = quote.market,
        source = %quote.source,
        mid = %quote.mid,
        ts = quote.ts,
        contract = %quote.contract,
        class = ?class,
        rules_version,
        window_secs,
        tolerance_bps = ?tolerance_bps,
        reference = ?reference,
        outside_bps = ?outside_bps,
        answer = ?answer,
        abstained,
        "the voter decided: {reason}"
    );
}
