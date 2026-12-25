//! Which pair of the artefacts held at a seq becomes its epoch's proof: the first that is new, has not failed within
//! `RETRY_AFTER`, and would do something. What a final block shows an earlier proof left an epoch never changes, so it
//! is kept, and the pairs it leaves nothing to do are passed over without being visited again.

use std::collections::BTreeSet;

use alloy::primitives::B256;
use tokio::time::Instant;
use tracing::{info, warn};

use crate::custody::Observed;
use crate::watch::chain::WatchChain;
use crate::watch::prove::Prover;
use crate::watch::prove::artefact::{Signed, artefact_hash, commitment, pair_of, pairs, pays};
use crate::watch::prove::outcome::Earlier;
use crate::watch::prove::state::{Proof, Stage};

/// What a final block shows an earlier proof left an epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Settled {
    /// Struck, so a pair that cannot pay does nothing.
    Struck,
    /// Struck with its reward claimed, so no pair does anything.
    Claimed,
}

impl Prover {
    /// Takes the best pair of `artefacts`, all held at seq `seq` of signer epoch `epoch`, as the epoch's proof, at the
    /// agreed block `observed`'s: the first that is new, has not failed within `RETRY_AFTER`, and would do something,
    /// striking an epoch not yet struck or claiming the reward of one whose reward no proof has claimed. A pair an
    /// earlier proof leaves nothing to do is passed over for good only once that proof is final. Whether the seq is
    /// done with: false while the epoch has a proof under way, its landed strike included until final, a pair of it is
    /// set aside, an earlier proof is not final, or a read failed, so the seq is judged again at the next poll.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    pub(crate) async fn consider(
        &mut self,
        chain: &impl WatchChain,
        observed: &Observed,
        (epoch, seq): (u64, u64),
        artefacts: &[Signed],
    ) -> anyhow::Result<bool> {
        // Done with only once no proof of the epoch is under way: a landed strike a reorganisation undoes may revert
        // when sent again, and its pair is then taken again from this seq.
        let held = self.proofs.epochs.get(&epoch);
        if held.is_some_and(|held| held.proof.is_some() || held.reward.is_some()) {
            return Ok(held.is_some_and(|held| held.proof.is_none() && held.reward.is_some()));
        }
        let now = Instant::now();
        self.failed_pairs.retain(|_, until| now < *until);
        let hashes: Vec<B256> = artefacts.iter().map(artefact_hash).collect();
        let id_of = |(i, j): (usize, usize)| pair_of(hashes[i], hashes[j]);
        // A pair set aside after its strike would revert is taken again once its time comes, so the seq stays.
        let aside =
            !self.failed_pairs.is_empty() && pairs(artefacts).any(|pair| self.failed_pairs.contains_key(&id_of(pair)));
        // A final strike leaves the pairs that can pay to look at, in the same call.
        let (id, a, b, paying) = loop {
            let settled = self.settled.get(&epoch).copied();
            if self.prune_aside(epoch, settled) {
                self.save()?;
            }
            if settled == Some(Settled::Claimed) {
                return Ok(!aside);
            }
            let tried = self.proofs.epochs.get(&epoch).map(|held| &held.tried);
            let fresh = pairs(artefacts)
                .filter(|&(i, j)| settled.is_none() || pays(&artefacts[i], &artefacts[j]))
                .map(|pair| (pair, id_of(pair)))
                .find(|(_, id)| !tried.is_some_and(|tried| tried.contains(id)) && !self.failed_pairs.contains_key(id));
            let Some(((i, j), id)) = fresh else { return Ok(!aside) };
            let (a, b) = (artefacts[i].clone(), artefacts[j].clone());
            let paying = pays(&a, &b);
            match self.earlier(chain, observed, epoch, (paying, self.fault_proof)).await {
                Ok(Earlier::Nothing) => break (id, a, b, paying),
                Ok(Earlier::Final(why)) => {
                    info!(epoch, seq, "a conflict the watcher holds is not proven: {why}");
                    self.settled.insert(epoch, if paying { Settled::Claimed } else { Settled::Struck });
                    self.resolve(epoch, &format!("nothing is left to prove: {why}"));
                }
                Ok(Earlier::Pending) => return Ok(false),
                Err(e) => {
                    warn!(epoch, seq, "whether signer epoch {epoch} is struck could not be read: {e:#}");
                    return Ok(false);
                }
            }
        };
        let commitment = paying.then(|| commitment(&a.artefact(), &b.artefact(), self.recipient));
        // A pair set aside after its strike landed and claimed nothing is taken again as that strike's once more.
        let restruck = self.proofs.aside.get(&epoch).into_iter().flatten().find_map(|aside| {
            (pair_of(artefact_hash(&aside.a), artefact_hash(&aside.b)) == id).then_some(aside.paged).flatten()
        });
        info!(
            epoch, seq, kind_a = ?a.kind, source_a = ?a.source, kind_b = ?b.kind, source_b = ?b.source, paying,
            "two artefacts of one signer epoch conflict: proving them"
        );
        let proof = Proof {
            seq,
            a,
            b,
            recipient: self.recipient,
            fault_proof: self.fault_proof,
            commitment,
            committed: None,
            stage: Stage::Planned,
            restruck,
        };
        let held = self.proofs.epochs.entry(epoch).or_default();
        held.tried.insert(id);
        held.proof = Some(proof);
        // Taken again, a pair set aside is the proof's, which keeps its artefacts.
        if let Some(kept) = self.proofs.aside.get_mut(&epoch) {
            kept.retain(|aside| pair_of(artefact_hash(&aside.a), artefact_hash(&aside.b)) != id);
            if kept.is_empty() {
                self.proofs.aside.remove(&epoch);
            }
        }
        self.save()?;
        Ok(false)
    }

    /// Lets go the pairs of `epoch` set aside that what a final block showed, `settled`, leaves nothing to do: every pair
    /// once the reward is claimed, those that cannot pay once the epoch is struck. Whether any went.
    fn prune_aside(&mut self, epoch: u64, settled: Option<Settled>) -> bool {
        let Some(kept) = self.proofs.aside.get_mut(&epoch) else { return false };
        let before = kept.len();
        match settled {
            None => return false,
            Some(Settled::Claimed) => kept.clear(),
            Some(Settled::Struck) => kept.retain(|aside| pays(&aside.a, &aside.b)),
        }
        let pruned = kept.len() != before;
        if kept.is_empty() {
            self.proofs.aside.remove(&epoch);
        }
        pruned
    }

    /// The signer epochs and seqs of the pairs set aside, which are judged again at every poll from what was kept of
    /// them.
    pub(super) fn aside_seqs(&self) -> BTreeSet<(u64, u64)> {
        self.proofs.aside.iter().flat_map(|(epoch, kept)| kept.iter().map(|aside| (*epoch, aside.seq))).collect()
    }

    /// The artefacts of the pairs set aside of signer epoch `epoch` at `seq`.
    pub(super) fn aside_at(&self, epoch: u64, seq: u64) -> Vec<Signed> {
        let kept = self.proofs.aside.get(&epoch).into_iter().flatten().filter(|aside| aside.seq == seq);
        kept.flat_map(|aside| [aside.a.clone(), aside.b.clone()]).collect()
    }
}
