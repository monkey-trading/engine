//! What a poll takes from a client's file (`watch::client`): each line checked as `FaultProof` checks it, and placed by
//! what the copy of the log holds at its seq. A line naming the copy's link there, or at a seq past the copy's tip, is
//! held in memory with the stream's frames (`evidence::Frames`), and every other line is written to
//! `evidence/answers.jsonl` at once: one the copy contradicts, and one it can never judge, at a seq it has passed
//! without keeping its link or with no copy open. A line that conflicts with anything held at its seq is written at
//! once too, after each line or frame memory holds there that it conflicts with, so both sides of a conflict are on
//! disk before the read passes the line.
//!
//! Each poll judges the lines held against the copy as it reaches them. A line the copy agreed with is written only
//! once an artefact at its seq names another history, here or in `gather`'s conflict pass, and is let go with its
//! history once memory holds as many as it can. A line the copy has not agreed with is written once the copy holds
//! another link at its seq, passes it without keeping its link or is no longer open, memory lets its history go, or the
//! file is cut short. The read goes on past a line memory alone holds, but the place kept in the client's file stays before
//! it, so a restart reads it again, as it was held (`ClientFile::agreed_earlier`); the read passes no line whose answer
//! is not written yet.

use tracing::{debug, warn};

use crate::custody::Observed;
use crate::standby::Follower;
use crate::watch::chain::WatchChain;
use crate::watch::client::ClientFile;
use crate::watch::evidence::{Answers, Evidence as _, Frames, Heads};
use crate::watch::prove::Prover;
use crate::watch::prove::artefact::{Signed, Source, conflicts};

impl Prover {
    /// Takes what a poll reads of `client`'s file (`ClientFile::read_new`) into `answers` and `frames`, judging each
    /// line against `follower`'s copy and what is held at its seq, and marks the file read as far as nothing is lost.
    /// The lines memory alone holds are judged again first, against the copy as it now stands.
    pub(in crate::watch) async fn take_client_lines(
        &mut self,
        (chain, observed): (&impl WatchChain, &Observed),
        client: &mut ClientFile,
        (answers, frames, heads): (&mut Answers, &mut Frames, &Heads),
        follower: Option<&Follower>,
    ) {
        // Read first: a file cut short leaves the lines held from it to be written now.
        let batch = client.read_new();
        let mut met = Vec::new();
        for held in client.held_mut() {
            let write = match verdict(follower, &held.line) {
                Verdict::Agrees => {
                    held.agreed = true;
                    false
                }
                Verdict::Contradicts => true,
                Verdict::Never => !held.agreed,
                // Memory let it go before the copy reached its seq.
                Verdict::Ahead => !held.agreed && !frames.holds(&held.line),
            };
            if write {
                met.push(held.line.clone());
            }
        }
        // A file cut short holds no place for the lines held from it: each the copy does not agree with is written.
        for held in client.orphans_mut() {
            held.agreed |= verdict(follower, &held.line) == Verdict::Agrees;
            if !held.agreed {
                met.push(held.line.clone());
            }
        }
        for line in met {
            if !answers.holds(&line) && !keep_with_partners(line, answers, frames) {
                // Nothing is done with, nor let go, until what is queued is written.
                return;
            }
        }
        let mut stop = None;
        for (start, signed) in &batch.lines {
            // A line naming what a client's answer kept proves needs no check, nor does one older than every answer
            // kept once as many are held as can be, which would only be written again.
            if answers.holds(signed) || answers.older_than_held(signed) {
                continue;
            }
            // A line an earlier run held as the copy agreed with it, read again by a restart, is held so again, though the
            // copy has since passed its seq without keeping its link.
            let said = match verdict(follower, signed) {
                Verdict::Never if client.agreed_earlier(*start) => Verdict::Agrees,
                said => said,
            };
            let held = matches!(said, Verdict::Agrees | Verdict::Ahead)
                && !self.contradicts_held(signed, (&*answers, &*frames, heads));
            let agreed = said == Verdict::Agrees;
            // Nor does a line memory would hold whose history memory holds already: the place kept stays before it, held
            // as that history's checked form, while memory alone holds it.
            if held && let Some(checked) = frames.at(signed.epoch, signed.seq).iter().find(|item| item.covers(signed)) {
                client.hold(*start, checked.clone(), agreed);
                continue;
            }
            let (kind, epoch, seq) = (signed.kind, signed.epoch, signed.seq);
            match self.verifies(chain, observed, signed).await {
                Ok(true) if held => {
                    frames.hold(signed.clone());
                    client.hold(*start, signed.clone(), agreed);
                }
                Ok(true) => {
                    if !keep_with_partners(signed.clone(), answers, frames) {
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
        // A line held is let go once it is written, or once memory lets go the history the copy agreed with; none while
        // a write waits. One the copy has not agreed with is written before it is let go.
        if !answers.writing() {
            client.release(|held| !answers.holds(&held.line) && (frames.holds(&held.line) || !held.agreed));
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

/// What `follower`'s copy says of the history a line names at its seq.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// It holds that link there: the history the published log holds.
    Agrees,
    /// It has not reached the seq, and judges the line as it gets there.
    Ahead,
    /// It holds another link there.
    Contradicts,
    /// It has passed the seq without keeping its link, long behind its tip or before the snapshot it went on from, or
    /// no copy is open: it can never judge the line.
    Never,
}

/// What `follower`'s copy says of `signed`'s history at its seq.
fn verdict(follower: Option<&Follower>, signed: &Signed) -> Verdict {
    let Some(replica) = follower.map(Follower::replica) else { return Verdict::Never };
    match replica.link_at(signed.seq) {
        Some(held) if Some(held.link) == signed.prefix => Verdict::Agrees,
        Some(_) => Verdict::Contradicts,
        None if replica.last_seq().is_none_or(|tip| tip < signed.seq) => Verdict::Ahead,
        None => Verdict::Never,
    }
}

/// Writes `signed` after each line or frame that memory holds at its seq and that it conflicts with, keeping the line
/// only once those are written; whether all of it is written.
fn keep_with_partners(signed: Signed, answers: &mut Answers, frames: &Frames) -> bool {
    let partners: Vec<Signed> =
        frames.at(signed.epoch, signed.seq).iter().filter(|held| conflicts(&signed, held)).cloned().collect();
    for partner in partners {
        answers.keep(partner);
    }
    if !answers.writing() {
        answers.keep(signed);
    }
    !answers.writing()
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

#[cfg(test)]
mod tests {
    use alloy::primitives::{B256, Bytes};

    use super::*;
    use crate::watch::prove::artefact::Kind;

    #[test]
    fn with_no_copy_open_a_line_can_never_be_judged() {
        let head = engine_wire::Head { epoch: 1, turn: 7, position: 1, seq: 5, prefix: [0xa1; 32] };
        let halves = (Bytes::from(vec![1; 65]), Bytes::new());
        let line = Signed::v2(Kind::Answer, (&head, B256::ZERO), halves, Source::Client);
        assert_eq!(verdict(None, &line), Verdict::Never, "so it is written at once");
    }
}
