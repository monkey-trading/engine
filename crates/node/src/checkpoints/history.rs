//! Accepted checkpoint history from the log's signed-parent chain and the vault's signer epochs.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, bail, ensure};
use engine_core::eip712::B256;
use engine_core::types::AccountId;

use crate::checkpoints::{AcceptedCheckpoint, CheckpointChain, Observation, SignerHistory, signature};
use crate::log::{Checkpoint, CheckpointDomain, CheckpointParent};

/// Authenticates every signed-parent checkpoint up to the finalized anchor with one vault read for
/// the anchor and one per signer epoch, not per checkpoint. The vault accepts a checkpoint only as
/// the child of its latest one and only under its signer at the time, so an unbroken signed-parent
/// chain that ends at the vault's own anchor is its accepted history, each checkpoint signed by an
/// epoch signer. `candidates` are those checkpoints in log order after `from`, the chain's start: none
/// for the log's start, or a daily snapshot's checkpoint, which a start reads no log before, whose
/// checkpoints' signers and roots through `from` the snapshot carries as `prior`, so a start from it knows the earlier
/// signers a replay from the log's start does, and takes a fallback checkpoint over any earlier link; `payout_epochs` are the epochs typed payouts name, and `earlier`
/// the seqs before `from` of the checkpoints they name, which the vault gives in one read.
/// Error cases:
/// - the chain breaks or misses the anchor, a signature fails, a signer has no epoch, or a custody
///   read fails
/// - the vault accepted no checkpoint at a seq of `earlier`
pub(crate) async fn accepted_history(
    chain: &impl CheckpointChain,
    at: &Observation,
    domain: CheckpointDomain,
    (anchor, from, prior): (CheckpointParent, CheckpointParent, &Prior),
    candidates: &[Checkpoint],
    payouts: (BTreeSet<u64>, BTreeSet<u64>),
) -> anyhow::Result<SignerHistory> {
    history_with(chain, at, domain, (anchor, from, prior), (candidates, &[]), payouts).await
}

/// `accepted_history` for a log whose gaps, commands published on chain where the log lacked its own entries, left it
/// without some checkpoint entries: each checkpoint a candidate names as its parent that no earlier link holds, the
/// anchor when the log holds no entry for it, and each of `named`, the checkpoints the log's payouts prove against,
/// that no link holds, is taken from the vault's record of it, as the vault accepted it. A replay then holds the root
/// the gap's edge proves there to that record (`Replay::restarted_at`).
/// Error cases:
/// - as `accepted_history`, or the vault accepted no checkpoint with the root named at such a seq
pub(crate) async fn accepted_history_over_gaps(
    chain: &impl CheckpointChain,
    at: &Observation,
    domain: CheckpointDomain,
    (anchor, from, prior): (CheckpointParent, CheckpointParent, &Prior),
    (candidates, named): (&[Checkpoint], &[CheckpointParent]),
    payouts: (BTreeSet<u64>, BTreeSet<u64>),
) -> anyhow::Result<SignerHistory> {
    // A walk that takes every link the log lacks finds them all, and any other break before the vault is read.
    let mut walk = SignedChain::starting(from, prior);
    let mut lacking = Vec::new();
    for checkpoint in candidates {
        if let Some(parent) = checkpoint.parent.filter(|parent| !walk.extends(checkpoint) && walk.lacks(*parent)) {
            lacking.push(parent);
            walk.take_vouched(parent, checkpoint.signer.parse().ok());
        }
        walk.take(checkpoint)?;
    }
    if anchor.has_checkpoint && walk.lacks(anchor) {
        lacking.push(anchor);
    }
    for link in named.iter().filter(|link| link.has_checkpoint && link.seq <= anchor.seq) {
        if !walk.holds(*link) && !lacking.contains(link) {
            lacking.push(*link);
        }
    }
    let mut vouched = Vec::with_capacity(lacking.len());
    for page in lacking.chunks(crate::checkpoints::APPROVAL_PAGE_SIZE) {
        let seqs: Vec<u64> = page.iter().map(|link| link.seq).collect();
        vouched.extend(chain.accepted_checkpoints(at, &seqs).await?);
    }
    for link in &lacking {
        let root = link.root.to_string();
        ensure!(
            vouched.iter().any(|accepted| accepted.seq == link.seq && accepted.root == root),
            "the log lacks the checkpoint at seq {}, and the vault accepted none there with root {root}",
            link.seq
        );
    }
    history_with(chain, at, domain, (anchor, from, prior), (candidates, &vouched), payouts).await
}

/// `accepted_history`, taking each of `vouched`, the vault's records of checkpoints the log lacks, as the link a
/// candidate names as its parent, or as the anchor, where no earlier link holds it.
/// Error cases:
/// - as `accepted_history`
async fn history_with(
    chain: &impl CheckpointChain,
    at: &Observation,
    domain: CheckpointDomain,
    (anchor, from, prior): (CheckpointParent, CheckpointParent, &Prior),
    (candidates, vouched): (&[Checkpoint], &[AcceptedCheckpoint]),
    (payout_epochs, earlier): (BTreeSet<u64>, BTreeSet<u64>),
) -> anyhow::Result<SignerHistory> {
    let evidence = at.lifecycle.as_ref().context("signer history requires canonical lifecycle evidence")?;
    let mut chain_from = SignedChain::starting(from, prior);
    let mut historical = prior.signers.iter().any(|signer| *signer != evidence.signer);
    let vouched_for = |link: CheckpointParent| {
        let root = link.root.to_string();
        vouched.iter().find(|accepted| accepted.seq == link.seq && accepted.root == root)
    };
    for checkpoint in candidates {
        if let Some(parent) =
            checkpoint.parent.filter(|parent| !chain_from.extends(checkpoint) && chain_from.lacks(*parent))
            && let Some(accepted) = vouched_for(parent)
        {
            chain_from.take_vouched(parent, Some(accepted.signer));
        }
        chain_from.take(checkpoint)?;
        signature::verify_domain(checkpoint, domain)?;
        historical |= checkpoint.signer.parse::<AccountId>()? != evidence.signer;
    }
    let vouched_anchor = vouched_for(anchor).filter(|_| anchor.has_checkpoint && chain_from.lacks(anchor)).cloned();
    if let Some(accepted) = &vouched_anchor {
        chain_from.take_vouched(anchor, Some(accepted.signer));
    }
    ensure!(chain_from.tip() == anchor, "signed parent chain does not end at the finalized vault anchor");
    let mut epochs = payout_epochs;
    epochs.extend(vouched.iter().map(|accepted| accepted.signer_epoch));
    let anchor_authority = match (vouched_anchor, candidates.last()) {
        (Some(accepted), _) => Some(accepted),
        (None, Some(last)) => {
            let accepted = chain.accepted_checkpoints(at, &[last.seq]).await?;
            let authority = accepted.first().context("vault lacks its finalized anchor")?.clone();
            authority.verify(last)?;
            epochs.insert(authority.signer_epoch);
            Some(authority)
        }
        (None, None) => None,
    };
    // The checkpoints before the chain's start that payouts after it name, as the vault accepted them.
    let earlier: Vec<u64> = earlier.into_iter().collect();
    let accepted_earlier = match earlier.is_empty() {
        true => Vec::new(),
        false => chain.accepted_checkpoints(at, &earlier).await?,
    };
    for seq in &earlier {
        ensure!(
            accepted_earlier.iter().any(|accepted| accepted.seq == *seq),
            "the vault accepted no checkpoint at seq {seq}, which a typed payout names"
        );
    }
    epochs.extend(accepted_earlier.iter().map(|accepted| accepted.signer_epoch));
    // Which epoch a retired signer held is unknown until every epoch is read.
    if historical {
        epochs.extend(1..=evidence.signer_epoch);
    }
    let mut history = SignerHistory::default();
    history.authenticate_epochs(chain, at, epochs).await?;
    for accepted in &accepted_earlier {
        ensure!(
            history.epochs.get(&accepted.signer_epoch) == Some(&accepted.signer),
            "checkpoint signer differs from immutable epoch history"
        );
    }
    history.checkpoints.extend(accepted_earlier);
    if let Some(authority) = anchor_authority {
        ensure!(
            history.epochs.get(&authority.signer_epoch) == Some(&authority.signer),
            "checkpoint signer differs from immutable epoch history"
        );
    }
    for accepted in vouched {
        ensure!(
            history.epochs.get(&accepted.signer_epoch) == Some(&accepted.signer),
            "checkpoint signer differs from immutable epoch history"
        );
    }
    history.checkpoints.extend(vouched.iter().cloned());
    for checkpoint in candidates {
        let signer = checkpoint.signer.parse::<AccountId>()?;
        let signer_epoch = history
            .epochs
            .iter()
            .rev()
            .find_map(|(epoch, named)| (*named == signer).then_some(*epoch))
            .context("checkpoint signer is absent from the vault's signer history")?;
        history.checkpoints.push(AcceptedCheckpoint {
            seq: checkpoint.seq,
            root: checkpoint.root.clone(),
            signer,
            signer_epoch,
        });
    }
    Ok(history)
}

/// Whether `checkpoint` covers more than the store's interval cap `max` from its parent. The store never takes such a
/// checkpoint, so it stands on no accepted chain. An older release signed such checkpoints after a missing interval
/// link, before the trading server rebuilt the link at an earlier seq. A chain that took one would refuse that link as
/// out of order.
pub(crate) fn past_cap(checkpoint: &Checkpoint, max: Option<u64>) -> bool {
    let interval = checkpoint.parent.and_then(|parent| parent.interval_to(checkpoint.seq));
    max.zip(interval).is_some_and(|(max, interval)| interval > max)
}

/// Returns `checkpoints` in log order without the branches a later checkpoint replaced. A checkpoint replaces a branch
/// when it is written after a checkpoint over the same parent, or over a descendant of that checkpoint, at the same or
/// a later seq. Every checkpoint entry follows its command, so only a rebuilt link, which the gate logs after the
/// commands since its seq, can do so. The gate rebuilds a link over a parent only once the vault has refused every
/// checkpoint the node signed over it. A link signed again in a later signer epoch replaces its earlier copy the same
/// way. The vault refused the branch, so it refused every checkpoint signed over the branch too. A chain that took the
/// branch would refuse the link as out of order.
///
/// A checkpoint at the seq and root of a kept one on another branch replaces that one too, with the checkpoints over
/// it before the replacement. The vault holds one checkpoint at a seq, and a link rebuilt over a fallback chain at a
/// dead main checkpoint's seq is the one it took.
pub(crate) fn without_replaced(checkpoints: Vec<Checkpoint>) -> Vec<Checkpoint> {
    type Key = (u64, String);
    let key = |seq: u64, root: &str| -> Key { (seq, root.to_lowercase()) };
    let parent_of = |checkpoint: &Checkpoint| checkpoint.parent.map(|parent| key(parent.seq, &parent.root.to_string()));
    let mut kept: Vec<Option<Checkpoint>> = Vec::with_capacity(checkpoints.len());
    // Where each kept checkpoint stands in `kept`, by seq and root, and the seqs and roots of those dropped.
    let mut live: std::collections::BTreeMap<Key, usize> = std::collections::BTreeMap::new();
    let mut dropped: BTreeSet<Key> = BTreeSet::new();
    let mut highest: Option<u64> = None;
    for checkpoint in checkpoints {
        let own = key(checkpoint.seq, &checkpoint.root);
        let parent = parent_of(&checkpoint);
        if parent.as_ref().is_some_and(|parent| dropped.contains(parent) && !live.contains_key(parent)) {
            dropped.insert(own);
            continue;
        }
        // Only a checkpoint at or below a kept one's seq can replace a branch.
        if let Some(parent) = parent.filter(|_| highest.is_some_and(|highest| checkpoint.seq <= highest)) {
            let from = live.get(&parent).map_or(0, |index| index + 1);
            let mut branch = BTreeSet::from([parent]);
            let mut over = Vec::new();
            for (index, held) in kept.iter().enumerate().skip(from) {
                if let Some(held) = held
                    && parent_of(held).is_some_and(|parent| branch.contains(&parent))
                {
                    branch.insert(key(held.seq, &held.root));
                    over.push(index);
                }
            }
            if over.iter().any(|index| kept[*index].as_ref().is_some_and(|held| held.seq >= checkpoint.seq)) {
                for index in over {
                    if let Some(held) = kept[index].take() {
                        let held = key(held.seq, &held.root);
                        live.remove(&held);
                        dropped.insert(held);
                    }
                }
            }
        }
        // A kept checkpoint at this one's seq and root on another branch, with those over it.
        if let Some(&index) = live.get(&own) {
            let mut branch = BTreeSet::from([own.clone()]);
            let mut over = vec![index];
            for (later, held) in kept.iter().enumerate().skip(index + 1) {
                if let Some(held) = held
                    && parent_of(held).is_some_and(|parent| branch.contains(&parent))
                {
                    branch.insert(key(held.seq, &held.root));
                    over.push(later);
                }
            }
            for index in over {
                if let Some(held) = kept[index].take() {
                    let held = key(held.seq, &held.root);
                    live.remove(&held);
                    dropped.insert(held);
                }
            }
        }
        live.insert(own, kept.len());
        highest = highest.max(Some(checkpoint.seq));
        kept.push(Some(checkpoint));
    }
    kept.into_iter().flatten().collect()
}

/// A signed-parent chain walked in log order from a start: each checkpoint extends the tip, or names an earlier link
/// as its parent, beside the links after it. Only the key that signed all of those links does so, at a seq none of them
/// stands at. The node signs the next checkpoint over the parent of one the vault refused for good, and a fallback
/// chain beside the main one while a link of it is not final (`checkpoints::chains`). It also rebuilds a link the chain
/// lacks, which the log holds after the checkpoints the node signed past the link's seq. Every link stays, so a later
/// checkpoint may extend any branch, and the tip is the last taken. Another key's chain beside them, a checkpoint
/// repeated, or two at one seq, breaks.
pub(crate) struct SignedChain {
    links: Vec<(CheckpointParent, Option<AccountId>)>,
}

/// What a daily snapshot carries of the checkpoints through its own, for a signed-parent chain that starts at it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Prior {
    /// The signers of every checkpoint through the snapshot's.
    pub signers: BTreeSet<AccountId>,
    /// The root of every checkpoint through the snapshot's, by seq.
    pub roots: BTreeMap<u64, B256>,
}

impl SignedChain {
    /// A chain at `from`: no checkpoint for the log's start.
    pub(crate) fn new(from: CheckpointParent) -> Self {
        Self { links: vec![(from, None)] }
    }

    /// A chain that starts at `from`. When `from` is a daily snapshot's checkpoint, the chain also holds the log's start
    /// and each checkpoint of `prior` before `from`, as a chain walked from the log's start would. The node signs a
    /// fallback checkpoint over one of them while the checkpoint after it is not final, and the log holds it after
    /// `from`. Every such link has the signer of `from` when `prior` holds one signer, and a checkpoint goes beside
    /// it only if it has that signer. When `prior` holds more than one, no later checkpoint goes beside them.
    pub(crate) fn starting(from: CheckpointParent, prior: &Prior) -> Self {
        if !from.has_checkpoint {
            return Self::new(from);
        }
        let mut signers = prior.signers.iter();
        let signer = signers.next().filter(|_| signers.next().is_none()).copied();
        let earlier = prior
            .roots
            .range(..from.seq)
            .map(|(seq, root)| (CheckpointParent { has_checkpoint: true, seq: *seq, root: *root }, signer));
        let mut links = vec![(CheckpointParent::default(), None)];
        links.extend(earlier);
        links.push((from, signer));
        Self { links }
    }

    /// The chain's last link.
    pub(crate) fn tip(&self) -> CheckpointParent {
        self.links.last().expect("a chain holds its start").0
    }

    /// Whether `checkpoint` extends the chain, the tip or an earlier link it may go beside.
    pub(crate) fn extends(&self, checkpoint: &Checkpoint) -> bool {
        self.at(checkpoint).is_some()
    }

    /// Whether `link` is past the chain's tip and no link holds it: a checkpoint the log lacks.
    fn lacks(&self, link: CheckpointParent) -> bool {
        link.has_checkpoint && link.seq > self.tip().seq && self.links.iter().all(|(held, _)| *held != link)
    }

    /// Whether a link of the chain is `link`.
    fn holds(&self, link: CheckpointParent) -> bool {
        self.links.iter().any(|(held, _)| *held == link)
    }

    /// Takes `link`, a checkpoint the log lacks that the vault accepted, signed by `signer`, as the chain's tip.
    fn take_vouched(&mut self, link: CheckpointParent, signer: Option<AccountId>) {
        self.links.push((link, signer));
    }

    /// Takes `checkpoint` as the chain's tip, beside the links after its parent, which stay.
    /// Error cases:
    /// - it does not extend the chain (`extends`), or its root is not a hash
    pub(crate) fn take(&mut self, checkpoint: &Checkpoint) -> anyhow::Result<()> {
        if self.at(checkpoint).is_none() {
            bail!("checkpoint at seq {} breaks the signed parent chain", checkpoint.seq)
        }
        let link = CheckpointParent { has_checkpoint: true, seq: checkpoint.seq, root: checkpoint.root.parse()? };
        self.links.push((link, checkpoint.signer.parse().ok()));
        Ok(())
    }

    /// The link `checkpoint` names as its parent, when every link after it is its signer's, at another seq.
    fn at(&self, checkpoint: &Checkpoint) -> Option<usize> {
        let (parent, signer) = (checkpoint.parent?, checkpoint.signer.parse::<AccountId>().ok()?);
        let at = self.links.iter().rposition(|(link, _)| *link == parent)?;
        let beside = &self.links[at + 1..];
        beside.iter().all(|(link, by)| *by == Some(signer) && link.seq != checkpoint.seq).then_some(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::eip712::B256;

    fn link(seq: u64) -> CheckpointParent {
        CheckpointParent { has_checkpoint: true, seq, root: B256::from([u8::try_from(seq).unwrap(); 32]) }
    }

    fn checkpoint(seq: u64, parent: u64, signer: u8) -> Checkpoint {
        Checkpoint {
            parent: Some(link(parent)),
            seq,
            root: link(seq).root.to_string(),
            signature: String::new(),
            pq_signature: None,
            signer: AccountId([signer; 20]).to_string(),
            domain: None,
            deferred_withdrawals: true,
            v3: None,
        }
    }

    /// A checkpoint extends the tip, or, signed by the key that signed every link after it, an earlier link, beside
    /// those links; another key's checkpoint over an earlier link, or one over no link, breaks the chain.
    #[test]
    fn a_chain_takes_one_keys_checkpoint_over_an_earlier_link_beside_those_after_it() {
        let mut chain = SignedChain::new(link(1));
        for (seq, parent) in [(2, 1), (3, 2), (4, 2), (5, 4)] {
            chain.take(&checkpoint(seq, parent, 7)).unwrap();
        }
        assert_eq!(chain.tip(), link(5), "4 beside 3, and 5 extends 4");
        assert!(chain.extends(&checkpoint(6, 3, 7)), "3 stays in the chain");
        assert!(!chain.extends(&checkpoint(6, 2, 8)), "another key goes beside none of the first's links");
        assert!(!chain.extends(&checkpoint(5, 4, 7)), "a checkpoint repeated supersedes nothing");
        assert!(chain.take(&checkpoint(6, 9, 7)).is_err(), "a parent the chain never held");
        chain.take(&checkpoint(6, 1, 7)).unwrap();
        assert_eq!(chain.tip(), link(6), "back to the start");
    }

    /// A checkpoint an older release signed past the cap, then the links rebuilt at earlier seqs and logged after it:
    /// the chain takes the links, with the one past the cap passed over or beside them.
    #[test]
    fn a_checkpoint_past_the_cap_is_passed_over_for_the_links_rebuilt_before_it() {
        let (past, first, second) = (checkpoint(25, 10, 7), checkpoint(20, 10, 7), checkpoint(30, 20, 7));
        assert!(past_cap(&past, Some(10)) && !past_cap(&first, Some(10)) && !past_cap(&past, None));
        for cap in [Some(10), None] {
            let mut chain = SignedChain::new(link(10));
            for checkpoint in [&past, &first, &second].into_iter().filter(|cp| !past_cap(cp, cap)) {
                chain.take(checkpoint).unwrap();
            }
            assert_eq!(chain.tip(), link(30));
        }
    }

    /// `checkpoint` signed under `epoch`.
    fn under(checkpoint: Checkpoint, epoch: u64) -> Checkpoint {
        let v3 = crate::log::CheckpointV3 {
            prefix: B256::ZERO,
            stamp: 0,
            inputs: B256::ZERO,
            epoch,
            assignment: Default::default(),
            seal_link: B256::ZERO,
            points: B256::ZERO,
        };
        Checkpoint { v3: Some(v3), ..checkpoint }
    }

    /// Links signed again in a later epoch replace the copies the vault refused, with the checkpoints signed over those
    /// copies before them. The chain takes what is left, and the later epoch's copies stand.
    #[test]
    fn a_link_signed_again_replaces_its_earlier_copy_and_the_checkpoints_over_it() {
        let (first, second, over) = (checkpoint(20, 10, 7), checkpoint(30, 20, 7), checkpoint(35, 30, 7));
        // The vault took the first link, and the second and the checkpoint over it were signed again past it.
        let logged = vec![
            under(first.clone(), 1),
            under(second.clone(), 1),
            under(over.clone(), 1),
            under(second.clone(), 2),
            under(checkpoint(40, 30, 7), 2),
        ];
        let mut chain = SignedChain::new(link(10));
        assert!(logged.iter().try_for_each(|checkpoint| chain.take(checkpoint)).is_err(), "both epochs' links");
        let kept = without_replaced(logged);
        assert_eq!(
            kept.iter().map(|cp| (cp.seq, cp.v3.unwrap().epoch)).collect::<Vec<_>>(),
            [(20, 1), (30, 2), (40, 2)]
        );
        let mut chain = SignedChain::new(link(10));
        kept.iter().for_each(|checkpoint| chain.take(checkpoint).unwrap());
        assert_eq!(chain.tip(), link(40));

        // Neither link was taken: both and the checkpoint over the second were signed again.
        let logged = vec![
            under(first.clone(), 1),
            under(second.clone(), 1),
            under(over.clone(), 1),
            under(first, 2),
            under(second, 2),
            under(over, 2),
        ];
        let kept = without_replaced(logged);
        assert_eq!(
            kept.iter().map(|cp| (cp.seq, cp.v3.unwrap().epoch)).collect::<Vec<_>>(),
            [(20, 2), (30, 2), (35, 2)]
        );
        let mut chain = SignedChain::new(link(10));
        kept.iter().for_each(|checkpoint| chain.take(checkpoint).unwrap());
        assert_eq!(chain.tip(), link(35));
    }

    /// A link rebuilt over a parent after the node signed a branch over it past the link's seq replaces that branch,
    /// which the vault refused. The chain takes the link beside the branch too.
    #[test]
    fn a_rebuilt_link_replaces_the_branch_the_vault_refused_over_its_parent() {
        // A main checkpoint over the anchor, one over it past the fallback boundary, then the link rebuilt there.
        let logged = vec![checkpoint(20, 10, 7), checkpoint(84, 20, 7), checkpoint(74, 10, 7), checkpoint(138, 74, 7)];
        let mut chain = SignedChain::new(link(10));
        logged.iter().for_each(|checkpoint| chain.take(checkpoint).unwrap());
        assert_eq!(chain.tip(), link(138), "the link beside the refused branch");
        let kept = without_replaced(logged);
        assert_eq!(kept.iter().map(|cp| cp.seq).collect::<Vec<_>>(), [74, 138]);
        let mut chain = SignedChain::new(link(10));
        kept.iter().for_each(|checkpoint| chain.take(checkpoint).unwrap());
        assert_eq!(chain.tip(), link(138));
    }

    /// A link rebuilt over a fallback chain's tip, after the gate moved onto that chain, goes beside the refused main
    /// branch that runs past the link's seq, and the checkpoint over the link extends it.
    #[test]
    fn a_link_over_a_fallback_tip_goes_beside_the_main_branch_past_it() {
        let logged = vec![
            checkpoint(20, 10, 7),
            checkpoint(74, 10, 7),
            checkpoint(100, 20, 7),
            checkpoint(150, 100, 7),
            checkpoint(138, 74, 7),
            checkpoint(165, 138, 7),
        ];
        let kept = without_replaced(logged);
        assert_eq!(kept.len(), 6, "no branch over the link's parent to replace");
        let mut chain = SignedChain::new(link(10));
        kept.iter().for_each(|checkpoint| chain.take(checkpoint).unwrap());
        assert_eq!(chain.tip(), link(165));
    }

    /// A link rebuilt over a fallback chain's tip at the seq and root of a main checkpoint the vault refused replaces
    /// that checkpoint and the main interval link over it, and the chain takes the links over the fallback tip.
    #[test]
    fn a_link_at_a_refused_main_checkpoints_seq_replaces_it() {
        // Fallback tip 74, main 100 over 20, the main checkpoint 138 over 100 and the main link 202 over it, then the
        // links rebuilt over 74 at 138 and 202.
        let main = checkpoint(138, 100, 7);
        let logged = vec![
            checkpoint(20, 10, 7),
            checkpoint(74, 10, 7),
            checkpoint(100, 20, 7),
            main.clone(),
            checkpoint(202, 138, 7),
            checkpoint(138, 74, 7),
            checkpoint(202, 138, 7),
        ];
        let kept = without_replaced(logged);
        let pairs: Vec<_> = kept.iter().map(|cp| (cp.seq, cp.parent.unwrap().seq)).collect();
        assert_eq!(pairs, [(20, 10), (74, 10), (100, 20), (138, 74), (202, 138)], "the main 138 and 202 replaced");
        let mut chain = SignedChain::new(link(10));
        kept.iter().for_each(|checkpoint| chain.take(checkpoint).unwrap());
        assert_eq!(chain.tip(), link(202));
    }

    /// A log with no link signed again keeps every checkpoint, a fallback chain beside the main one included.
    #[test]
    fn a_log_with_no_link_signed_again_keeps_every_checkpoint() {
        let logged = vec![checkpoint(20, 10, 7), checkpoint(25, 20, 7), checkpoint(30, 20, 7), checkpoint(40, 30, 7)];
        assert_eq!(without_replaced(logged.clone()), logged);
    }

    /// A main chain and the fallback chain beside it, signed in turn while a main link is not final, each extends its
    /// own branch: the fallback link over the anchor leaves the main link it went beside in the chain, and the next
    /// main link extends it.
    #[test]
    fn a_main_chain_and_its_fallback_chain_interleaved_both_extend() {
        let mut chain = SignedChain::new(link(1));
        // Main 2 over 1, fallback 65 over 1, main 66 over 2, fallback 129 over 65, main 130 over 66.
        for (seq, parent) in [(2, 1), (65, 1), (66, 2), (129, 65), (130, 66)] {
            chain.take(&checkpoint(seq, parent, 7)).unwrap();
        }
        assert_eq!(chain.tip(), link(130));
    }

    /// A chain that starts at a snapshot's checkpoint holds the log's start and the checkpoints the snapshot carries
    /// before it, so a fallback checkpoint over any of them goes beside the links after it. Only the snapshot's one
    /// signer may do so, and with no one signer known, none may.
    #[test]
    fn a_chain_from_a_snapshot_holds_the_logs_start_and_the_checkpoints_before_it() {
        let signer = AccountId([7; 20]);
        let roots = [(2, link(2).root), (3, link(3).root)].into();
        let prior = Prior { signers: BTreeSet::from([signer]), roots };
        let over_start = Checkpoint { parent: Some(CheckpointParent::default()), ..checkpoint(39, 0, 7) };
        let mut chain = SignedChain::starting(link(3), &prior);
        assert!(chain.extends(&over_start), "over the log's start");
        assert!(chain.extends(&checkpoint(39, 2, 7)), "over a checkpoint the snapshot carries");
        assert!(chain.extends(&checkpoint(39, 3, 7)), "over the snapshot's checkpoint");
        assert!(!chain.extends(&checkpoint(39, 2, 8)), "another key goes beside none of the snapshot's links");
        assert!(!SignedChain::new(link(3)).extends(&over_start), "a chain with no seeds holds none of them");
        chain.take(&over_start).unwrap();
        assert_eq!(chain.tip(), link(39));

        let unknown = Prior { signers: BTreeSet::from([signer, AccountId([8; 20])]), ..prior.clone() };
        let chain = SignedChain::starting(link(3), &unknown);
        assert!(!chain.extends(&over_start), "no one signer for the links before the snapshot's");
        assert!(chain.extends(&checkpoint(39, 3, 7)), "the tip is still extended");
        assert_eq!(SignedChain::starting(link(3), &Prior::default()).tip(), link(3));
    }
}
