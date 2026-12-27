//! What a poll takes from a client's file (`watch::client`): each line checked as `FaultProof` checks it, and placed by
//! what the copy of the log holds at its seq. A line naming the copy's link there agrees with the published log, and is
//! held in memory with the stream's frames (`evidence::Frames`) until an artefact at its seq names another history;
//! every other line, one the copy contradicts or cannot judge, is written to `evidence/answers.jsonl` at once. A line
//! that conflicts with anything held at its seq is written at once too, after each line or frame memory holds there that
//! it conflicts with, so both sides of a conflict are on disk before the read passes the line. The read passes no line
//! whose answer is not written yet. What memory holds is written only at a poll that finds another history at its seq,
//! here or in `gather`'s conflict pass, so a restart before then loses it.

use tracing::{debug, warn};

use crate::custody::Observed;
use crate::standby::Follower;
use crate::watch::chain::WatchChain;
use crate::watch::client::ClientFile;
use crate::watch::evidence::{Answers, Frames, Heads};
use crate::watch::prove::Prover;
use crate::watch::prove::artefact::{Signed, Source, conflicts};

impl Prover {
    /// Takes what a poll reads of `client`'s file (`ClientFile::read_new`) into `answers` and `frames`, judging each
    /// line against `follower`'s copy and what is held at its seq, and marks the file read as far as nothing is lost.
    pub(in crate::watch) async fn take_client_lines(
        &mut self,
        (chain, observed): (&impl WatchChain, &Observed),
        client: &mut ClientFile,
        (answers, frames, heads): (&mut Answers, &mut Frames, &Heads),
        follower: Option<&Follower>,
    ) {
        let batch = client.read_new();
        let mut stop = None;
        for (start, signed) in &batch.lines {
            // A line naming what a client's answer kept proves needs no check, nor does one older than every answer
            // kept once as many are held as can be, which would only be written again.
            if answers.holds(signed) || answers.older_than_held(signed) {
                continue;
            }
            let agrees = agrees_with_the_copy(follower, signed);
            let contradicts = self.contradicts_held(signed, (&*answers, &*frames, heads));
            // Nor does a line that would be held in memory alone that memory holds already.
            if agrees && !contradicts && frames.holds(signed) {
                continue;
            }
            let (kind, epoch, seq) = (signed.kind, signed.epoch, signed.seq);
            match self.verifies(chain, observed, signed).await {
                Ok(true) if agrees && !contradicts => _ = frames.hold(signed.clone()),
                Ok(true) => {
                    // Each side of a conflict that memory alone holds is written before the line, which the client's
                    // file still holds while it is unwritten, and all before the read passes it.
                    let partners: Vec<Signed> =
                        frames.at(epoch, seq).iter().filter(|held| conflicts(signed, held)).cloned().collect();
                    for partner in partners {
                        answers.keep(partner);
                    }
                    if !answers.writing() {
                        answers.keep(signed.clone());
                    }
                    if answers.writing() {
                        stop = Some(*start);
                        break;
                    }
                }
                Ok(false) => {
                    warn!(epoch, seq, "a client's v2 {kind:?} does not verify under its epoch's key: passed over")
                }
                // A check that cannot finish, as while the providers have no quorum, stops the read: its line and those
                // after it are read again at the next poll.
                Err(e) => {
                    debug!(epoch, seq, "a client's v2 {kind:?} could not be checked yet: {e:#}");
                    stop = Some(*start);
                    break;
                }
            }
        }
        client.done(&batch, stop);
    }

    /// Whether `signed` conflicts with anything held at its signer epoch and seq: a kept head, a client's answer, what
    /// memory holds, a posted form, or a pair set aside in the proofs' progress.
    fn contradicts_held(&self, signed: &Signed, (answers, frames, heads): (&Answers, &Frames, &Heads)) -> bool {
        let (epoch, seq) = (signed.epoch, signed.seq);
        let heads = heads.at(epoch, seq).iter().filter_map(|head| Signed::head_v2(head, Source::Kept).ok());
        let held = answers.at(epoch, seq).iter().chain(frames.at(epoch, seq)).cloned();
        let posted = self.held_at(epoch, seq).into_iter().chain(self.aside_at(epoch, seq));
        heads.chain(held).chain(posted).any(|other| conflicts(signed, &other))
    }
}

/// Whether `signed` names the link `follower`'s copy holds at its seq: the history the published log holds there. A seq
/// the copy holds no link at, past its tip or long behind it, or no copy at all, agrees with nothing.
fn agrees_with_the_copy(follower: Option<&Follower>, signed: &Signed) -> bool {
    let held = follower.and_then(|follower| follower.replica().link_at(signed.seq));
    held.is_some_and(|held| Some(held.link) == signed.prefix)
}

#[cfg(test)]
impl Prover {
    /// Holds `form`, a checkpoint or a head, as the signed form its posting's transaction carried, read under `pair`,
    /// as a poll that read it does.
    pub(in crate::watch) fn hold_posted(&mut self, form: Signed, pair: crate::watch::prove::posted::Pair) {
        if form.kind == crate::watch::prove::artefact::Kind::Checkpoint {
            self.posted.insert((form.seq, form.root.unwrap_or_default()), (form, None, pair));
        } else {
            self.heads.insert((form.epoch, form.seq, form.prefix.unwrap_or_default()), (form, pair));
        }
    }

    /// Holds the conflicting pair `a` and `b` as set aside, as a pair whose strike would revert is.
    pub(in crate::watch) fn hold_aside(&mut self, a: Signed, b: Signed) {
        let aside = crate::watch::prove::state::Aside { seq: a.seq, a, b, paged: None };
        self.proofs.aside.entry(aside.a.epoch).or_default().push(aside);
    }
}
