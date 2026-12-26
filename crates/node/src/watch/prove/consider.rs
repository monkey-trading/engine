//! Which pair of the artefacts held at a seq becomes its epoch's proof: the first that is new, has not failed within
//! `RETRY_AFTER`, and would do something. What a final block shows an earlier proof left an epoch never changes, so it
//! is kept, and the pairs it leaves nothing to do are passed over without being visited again.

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
    /// done with: false while the epoch has a proof under way, a pair of it is set aside, an earlier proof is not
    /// final, or a read failed, so the seq is judged again at the next poll.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    pub(crate) async fn consider(
        &mut self,
        chain: &impl WatchChain,
        observed: &Observed,
        (epoch, seq): (u64, u64),
        artefacts: &[Signed],
    ) -> anyhow::Result<bool> {
        let held = self.proofs.epochs.get(&epoch);
        if held.is_some_and(|held| held.proof.is_some() || held.reward.is_some()) {
            return Ok(held.is_some_and(|held| held.reward.is_some()));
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
        };
        let held = self.proofs.epochs.entry(epoch).or_default();
        held.tried.insert(id);
        held.proof = Some(proof);
        self.save()?;
        Ok(false)
    }
}
