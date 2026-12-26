//! MONKEY and USDC claim proofs at the checkpoint the vault pays them against.
//!
//! The vault checks a claim against the root of the checkpoint it names, once that checkpoint is
//! recorded in the signer epoch in force and settled, past its challenge window with no hold on it or
//! an earlier checkpoint, and the tree keeps only the newest released checkpoint, which runs ahead of
//! the vault while posting lags. So the root worker keeps, for the accounts that asked for a proof
//! lately, the proof each new checkpoint gives them, back to the newest settled checkpoint. The answer
//! is the proof at that checkpoint, which the vault pays now, with the proof at the newest accepted
//! checkpoint beside it when that is a later one, which it pays once that checkpoint is settled. An
//! account is watched from its first request, so that first answer is the newest proof and not yet
//! claimable. A proof served at a recorded checkpoint stays good while
//! later ones post; a change of signer ends it, and the next signer's first checkpoint proves at least
//! as much.

use std::collections::BTreeMap;

use engine_core::emissions::TokenUnits;
use engine_core::merkle::tree::{StateTree, Version};
use engine_core::merkle::{DistributionProof, EntitlementProof};
use engine_core::staking::UsdcUnits;
use engine_core::types::AccountId;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::checkpoints::LatestCheckpoint;

/// Accounts whose proofs each checkpoint retains; the least recently asked leaves first.
const MAX_WATCHED: usize = 128;
/// Retained proofs per kind, a ceiling: the checkpoints from the newest past its window to the newest, the posting
/// queue's 64 among them, though each checkpoint waits for the last to be final, so few are held at once.
const MAX_HELD: usize = MAX_WATCHED * 66;

/// A cumulative claim proof, as the vault's claim takes it.
pub trait Proved: Clone {
    /// The cumulative amount the proof names.
    type Amount: Copy + Serialize + DeserializeOwned;
    fn seq(&self) -> u64;
    fn entitled(&self) -> Self::Amount;
}

impl Proved for EntitlementProof {
    type Amount = TokenUnits;
    fn seq(&self) -> u64 {
        self.seq
    }
    fn entitled(&self) -> TokenUnits {
        self.entitled
    }
}

impl Proved for DistributionProof {
    type Amount = UsdcUnits;
    fn seq(&self) -> u64 {
        self.seq
    }
    fn entitled(&self) -> UsdcUnits {
        self.entitled
    }
}

/// A claim proof and what it is proven against. The proof's fields come first and unchanged; the
/// rest says whether the vault can check it now.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(bound(serialize = "P: Serialize", deserialize = "P: DeserializeOwned"))]
pub struct ClaimAnswer<P: Proved> {
    #[serde(flatten)]
    pub proof: P,
    /// The latest checkpoint the node has seen the vault record in its signer epoch in force, `null`
    /// before it has seen one, or once the signer that recorded it is replaced or retired.
    pub accepted_seq: Option<u64>,
    /// The newest checkpoint the node's log holds durably.
    pub newest_seq: u64,
    /// The account's cumulative amount at that checkpoint: what the proof will name once the vault
    /// accepts it. Never below the proof's own `entitled`.
    pub newest_entitled: P::Amount,
    /// Whether the proof is against a checkpoint the vault has recorded under the signer in force, so the vault checks it
    /// once `payable_from` has
    /// passed, and goes on checking it as later checkpoints post; a withdrawal pause still holds a USDC
    /// claim, and the cap on payments against young checkpoints a USDC claim against a young one.
    /// Otherwise the proof waits for the vault to record its seq, and a seq a replaced or retired signer
    /// recorded never pays again, so a client asks again rather than keep it.
    pub claimable: bool,
    /// When the challenge window of the proof's checkpoint ends, in Unix seconds, from which the vault pays
    /// the proof, while it is `claimable`; `null` otherwise, or before the node has read it. Past when the
    /// proof is at the newest checkpoint past its window.
    pub payable_from: Option<u64>,
    /// The proof at `accepted_seq`, when that is a later checkpoint than the proof's, with when its window ends: the
    /// vault pays it from then, for the amount it names, which can be the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub later: Option<Later<P>>,
}

/// A claim proof at a checkpoint newer than the one the answer's proof is at.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(bound(serialize = "P: Serialize", deserialize = "P: DeserializeOwned"))]
pub struct Later<P: Proved> {
    pub proof: P,
    /// When the challenge window of the proof's checkpoint ends, in Unix seconds; `null` before the node has
    /// read it.
    pub payable_from: Option<u64>,
}

type Held<P> = BTreeMap<(u64, AccountId), P>;

/// The watched accounts and the proofs retained for them.
#[derive(Default)]
pub(crate) struct Claims {
    watched: BTreeMap<AccountId, u64>,
    asked: u64,
    accepted: Option<u64>,
    /// When the accepted checkpoint's challenge window ends, once read.
    payable_from: Option<u64>,
    /// The newest checkpoint past its challenge window that a claim can prove against, and when its window ended.
    past_window: Option<(u64, u64)>,
    entitlements: Held<EntitlementProof>,
    distributions: Held<DistributionProof>,
}

impl Claims {
    /// Notes the vault's latest checkpoint: one a claim can prove against is accepted, and the proofs
    /// of the ones before the newest past its window go. Under a signer that has not recorded one, none is accepted until it
    /// does; the proofs held for its first checkpoint stay.
    pub(super) fn accept(&mut self, latest: LatestCheckpoint) {
        if !latest.claimable {
            (self.accepted, self.payable_from, self.past_window) = (None, None, None);
            return;
        }
        let accepted = self.accepted.map_or(latest.seq, |known| known.max(latest.seq));
        if accepted == latest.seq {
            self.payable_from = latest.payable_from;
        }
        self.accepted = Some(accepted);
        // Never back to an older checkpoint past its window, and none when the vault names none a claim can prove
        // against now, as after a change of signer that has recorded no checkpoint past its window yet.
        self.past_window = latest.past_window.map(|past| match self.past_window {
            Some(known) if known.0 > past.0 => known,
            _ => past,
        });
        // The proofs before the newest past its window can never pay more than it does; with none past, all are kept.
        let keep_from = self.past_window.map_or(0, |(seq, _)| seq);
        self.entitlements = self.entitlements.split_off(&(keep_from, AccountId([0; 20])));
        self.distributions = self.distributions.split_off(&(keep_from, AccountId([0; 20])));
    }

    /// The watched accounts, whose proofs each new checkpoint's version is captured for.
    pub(super) fn watched(&self) -> Vec<AccountId> {
        self.watched.keys().copied().collect()
    }

    /// Keeps `account`'s proofs at `version`, a checkpoint just committed.
    pub(super) fn capture(&mut self, tree: &StateTree, version: &Version, account: AccountId) {
        Self::keep(&mut self.entitlements, tree.entitlement_proof(version, account), account);
        Self::keep(&mut self.distributions, tree.distribution_proof(version, account), account);
    }

    /// The account's MONKEY proof, at the newest checkpoint past its window or else the accepted one when one is
    /// retained for it, and otherwise at `newest`, the newest released checkpoint.
    pub(super) fn entitlement(
        &mut self,
        tree: &StateTree,
        newest: &Version,
        account: AccountId,
    ) -> Option<ClaimAnswer<EntitlementProof>> {
        self.watch(account);
        let newest = tree.entitlement_proof(newest, account)?;
        Self::keep(&mut self.entitlements, Some(newest.clone()), account);
        Some(Self::answer(&self.entitlements, self.standing(), account, newest))
    }

    /// The account's USDC distribution proof, at the newest checkpoint past its window or else the accepted one
    /// when one is retained for it, and otherwise at `newest`, the newest released checkpoint.
    pub(super) fn distribution(
        &mut self,
        tree: &StateTree,
        newest: &Version,
        account: AccountId,
    ) -> Option<ClaimAnswer<DistributionProof>> {
        self.watch(account);
        let newest = tree.distribution_proof(newest, account)?;
        Self::keep(&mut self.distributions, Some(newest.clone()), account);
        Some(Self::answer(&self.distributions, self.standing(), account, newest))
    }

    fn watch(&mut self, account: AccountId) {
        self.asked += 1;
        self.watched.insert(account, self.asked);
        if self.watched.len() > MAX_WATCHED
            && let Some(stalest) = self.watched.iter().min_by_key(|(_, asked)| **asked).map(|(account, _)| *account)
        {
            self.watched.remove(&stalest);
        }
    }

    fn keep<P: Proved>(held: &mut Held<P>, proof: Option<P>, account: AccountId) {
        let Some(proof) = proof else { return };
        held.insert((proof.seq(), account), proof);
        while held.len() > MAX_HELD {
            held.pop_first();
        }
    }

    /// Where the vault stands for the answers: its latest checkpoint and when that one's window ends, and the
    /// newest checkpoint past its window.
    fn standing(&self) -> Standing {
        Standing { accepted: self.accepted, payable_from: self.payable_from, past_window: self.past_window }
    }

    fn answer<P: Proved>(held: &Held<P>, standing: Standing, account: AccountId, newest: P) -> ClaimAnswer<P> {
        let Standing { accepted, payable_from, past_window } = standing;
        let at = |seq: Option<u64>| seq.and_then(|seq| held.get(&(seq, account)));
        let at_past = at(past_window.map(|(seq, _)| seq));
        let at_accepted = at(accepted);
        let (newest_seq, newest_entitled) = (newest.seq(), newest.entitled());
        // The proof the vault pays now is the newest one past its window; before one is, the accepted one, which it
        // pays when its own window ends.
        let (proof, payable) = match (at_past, past_window) {
            (Some(proof), Some((_, ended))) => (Some(proof), Some(ended)),
            _ => (at_accepted, payable_from),
        };
        let later = at_past
            .zip(at_accepted)
            .filter(|(past, accepted)| accepted.seq() > past.seq())
            .map(|(_, accepted)| Later { proof: accepted.clone(), payable_from });
        ClaimAnswer {
            claimable: proof.is_some(),
            payable_from: proof.and(payable),
            proof: proof.cloned().unwrap_or(newest),
            accepted_seq: accepted,
            newest_seq,
            newest_entitled,
            later,
        }
    }
}

/// What the answers read of the vault.
#[derive(Clone, Copy)]
struct Standing {
    accepted: Option<u64>,
    payable_from: Option<u64>,
    past_window: Option<(u64, u64)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAKER: AccountId = AccountId([7; 20]);

    /// The vault's latest checkpoint under the signer that recorded it.
    fn recorded(seq: u64) -> LatestCheckpoint {
        LatestCheckpoint {
            seq,
            claimable: true,
            payable_from: Some(1_800_000_000 + seq),
            exit_seq: None,
            past_window: None,
        }
    }

    /// A distribution proof at `seq` naming `entitled`; its path is not checked here.
    fn distribution(seq: u64, entitled: u128) -> DistributionProof {
        DistributionProof {
            seq,
            root: [seq as u8; 32].into(),
            account: STAKER,
            entitled: UsdcUnits(entitled),
            siblings: Vec::new(),
        }
    }

    /// The distribution answer the watched `claims` give for `newest`.
    fn ask(claims: &mut Claims, newest: DistributionProof) -> ClaimAnswer<DistributionProof> {
        Claims::keep(&mut claims.distributions, Some(newest.clone()), STAKER);
        Claims::answer(&claims.distributions, claims.standing(), STAKER, newest)
    }

    #[test]
    fn a_distribution_is_proven_at_the_accepted_checkpoint_while_the_vault_lags() {
        let mut claims = Claims::default();
        Claims::keep(&mut claims.distributions, Some(distribution(10, 5_000)), STAKER);
        Claims::keep(&mut claims.distributions, Some(distribution(11, 5_000)), STAKER);
        claims.accept(recorded(10));
        let answer = ask(&mut claims, distribution(12, 5_000));
        assert_eq!((answer.proof.seq, answer.claimable), (10, true));
        assert_eq!((answer.accepted_seq, answer.newest_seq), (Some(10), 12));
    }

    /// A claimable proof names when the vault pays it, the end of the accepted checkpoint's challenge window,
    /// which a lower report leaves as it was; a proof that is not claimable names none.
    #[test]
    fn a_claimable_proof_names_when_its_checkpoints_window_ends() {
        let mut claims = Claims::default();
        Claims::keep(&mut claims.distributions, Some(distribution(10, 5_000)), STAKER);
        let answer = ask(&mut claims, distribution(12, 5_000));
        assert_eq!((answer.claimable, answer.payable_from), (false, None));
        claims.accept(recorded(10));
        let answer = ask(&mut claims, distribution(12, 5_000));
        assert_eq!((answer.claimable, answer.payable_from), (true, Some(1_800_000_010)));
        claims.accept(recorded(9));
        assert_eq!(ask(&mut claims, distribution(12, 5_000)).payable_from, Some(1_800_000_010));
        Claims::keep(&mut claims.distributions, Some(distribution(11, 5_000)), STAKER);
        claims.accept(recorded(11));
        assert_eq!(ask(&mut claims, distribution(12, 5_000)).payable_from, Some(1_800_000_011));
        claims.accept(LatestCheckpoint {
            seq: 11,
            claimable: false,
            payable_from: None,
            exit_seq: None,
            past_window: None,
        });
        assert_eq!(ask(&mut claims, distribution(12, 5_000)).payable_from, None);
    }

    #[test]
    fn a_caught_up_vault_gets_the_newest_distribution_proof() {
        let mut claims = Claims::default();
        claims.accept(recorded(12));
        let answer = ask(&mut claims, distribution(12, 5_000));
        assert_eq!((answer.proof.seq, answer.claimable), (12, true));
    }

    #[test]
    fn a_distribution_that_grew_after_the_accepted_root_is_proven_at_what_it_was_then() {
        let mut claims = Claims::default();
        Claims::keep(&mut claims.distributions, Some(distribution(10, 5_000)), STAKER);
        claims.accept(recorded(10));
        let answer = ask(&mut claims, distribution(12, 9_000));
        assert_eq!((answer.proof.entitled, answer.newest_entitled), (UsdcUnits(5_000), UsdcUnits(9_000)));
        assert!(answer.claimable);
    }

    #[test]
    fn with_no_accepted_checkpoint_or_none_retained_a_distribution_waits() {
        let mut claims = Claims::default();
        Claims::keep(&mut claims.distributions, Some(distribution(10, 5_000)), STAKER);
        let answer = ask(&mut claims, distribution(12, 5_000));
        assert_eq!((answer.proof.seq, answer.accepted_seq, answer.claimable), (12, None, false));
        // The vault's checkpoint is one the account was not retained at.
        claims.accept(recorded(11));
        let answer = ask(&mut claims, distribution(12, 5_000));
        assert_eq!((answer.proof.seq, answer.claimable), (12, false));
    }

    #[test]
    fn a_checkpoint_past_its_window_drops_the_proofs_before_it_and_the_accepted_one_never_goes_back() {
        let mut claims = Claims::default();
        for seq in [10, 11, 12] {
            Claims::keep(&mut claims.distributions, Some(distribution(seq, 5_000)), STAKER);
        }
        claims.accept(with_window(11, 11, 1_799_999_000));
        assert_eq!(claims.distributions.keys().map(|(seq, _)| *seq).collect::<Vec<_>>(), [11, 12]);
        claims.accept(recorded(10));
        assert_eq!(claims.accepted, Some(11), "a lower report does not move the accepted checkpoint back");
    }

    #[test]
    fn a_signer_that_has_recorded_no_checkpoint_leaves_nothing_claimable_until_it_does() {
        let mut claims = Claims::default();
        for seq in [10, 11] {
            Claims::keep(&mut claims.distributions, Some(distribution(seq, 5_000)), STAKER);
        }
        claims.accept(recorded(10));
        assert_eq!(ask(&mut claims, distribution(11, 5_000)).proof.seq, 10);

        // The vault's latest is still the old signer's.
        claims.accept(LatestCheckpoint {
            seq: 10,
            claimable: false,
            payable_from: None,
            exit_seq: None,
            past_window: None,
        });
        let answer = ask(&mut claims, distribution(11, 5_000));
        assert_eq!((answer.proof.seq, answer.accepted_seq, answer.claimable), (11, None, false));

        // The next signer's first checkpoint is the one the account's proof was kept for.
        claims.accept(recorded(11));
        let answer = ask(&mut claims, distribution(12, 5_000));
        assert_eq!((answer.proof.seq, answer.accepted_seq, answer.claimable), (11, Some(11), true));
    }

    #[test]
    fn the_watched_accounts_and_the_retained_proofs_are_bounded() {
        let mut claims = Claims::default();
        for n in 0..=MAX_WATCHED as u8 {
            claims.watch(AccountId([n; 20]));
        }
        assert_eq!(claims.watched.len(), MAX_WATCHED);
        assert!(!claims.watched.contains_key(&AccountId([0; 20])), "the least recently asked leaves first");
        for seq in 0..(MAX_HELD as u64 + 5) {
            Claims::keep(&mut claims.distributions, Some(distribution(seq, 1)), STAKER);
        }
        assert_eq!(claims.distributions.len(), MAX_HELD);
        assert_eq!(claims.distributions.keys().next().map(|(seq, _)| *seq), Some(5));
    }

    /// The vault's latest checkpoint at `seq` with the newest one past its window at `past`, which ended at `ended`.
    fn with_window(seq: u64, past: u64, ended: u64) -> LatestCheckpoint {
        LatestCheckpoint { past_window: Some((past, ended)), ..recorded(seq) }
    }

    /// The vault pays the proof at the newest checkpoint past its window now, so the answer is that one, payable
    /// from its window's end; the proof at the newer accepted checkpoint is offered beside it, with its own time.
    #[test]
    fn the_answer_is_the_proof_past_its_window_with_the_accepted_one_beside_it() {
        let mut claims = Claims::default();
        for (seq, entitled) in [(10, 5_000), (11, 6_000), (12, 7_000)] {
            Claims::keep(&mut claims.distributions, Some(distribution(seq, entitled)), STAKER);
        }
        claims.accept(with_window(12, 10, 1_799_999_000));
        let answer = ask(&mut claims, distribution(13, 8_000));
        assert_eq!((answer.proof.seq, answer.claimable, answer.payable_from), (10, true, Some(1_799_999_000)));
        assert_eq!((answer.accepted_seq, answer.newest_seq), (Some(12), 13));
        let later = answer.later.expect("a newer accepted checkpoint is offered");
        assert_eq!(
            (later.proof.seq, later.proof.entitled, later.payable_from),
            (12, UsdcUnits(7_000), Some(1_800_000_012))
        );
    }

    /// With the accepted checkpoint itself past its window there is no later proof to offer; with none past its
    /// window the accepted proof is the answer, as it was, and every retained proof is kept for when one passes.
    #[test]
    fn a_caught_up_window_offers_nothing_later_and_none_past_keeps_every_proof() {
        let mut claims = Claims::default();
        for seq in [10, 11, 12] {
            Claims::keep(&mut claims.distributions, Some(distribution(seq, 5_000)), STAKER);
        }
        claims.accept(recorded(11));
        assert_eq!(claims.distributions.len(), 3, "none is past its window, so none is dropped");
        let answer = ask(&mut claims, distribution(12, 5_000));
        assert_eq!((answer.proof.seq, answer.payable_from, answer.later.is_none()), (11, Some(1_800_000_011), true));
        claims.accept(with_window(11, 11, 1_799_999_500));
        let answer = ask(&mut claims, distribution(12, 5_000));
        assert_eq!((answer.proof.seq, answer.payable_from, answer.later.is_none()), (11, Some(1_799_999_500), true));
        assert_eq!(claims.distributions.keys().map(|(seq, _)| *seq).collect::<Vec<_>>(), [11, 12], "10 is behind it");
    }

    /// The newest checkpoint past its window moves on as windows pass, dropping the proofs behind it, and a lower
    /// report never moves it back.
    #[test]
    fn the_window_moves_forward_and_never_back() {
        let mut claims = Claims::default();
        for seq in [10, 11, 12] {
            Claims::keep(&mut claims.distributions, Some(distribution(seq, 5_000)), STAKER);
        }
        claims.accept(with_window(12, 10, 1_799_999_000));
        claims.accept(with_window(12, 11, 1_799_999_500));
        assert_eq!(ask(&mut claims, distribution(12, 5_000)).proof.seq, 11);
        assert_eq!(claims.distributions.keys().map(|(seq, _)| *seq).collect::<Vec<_>>(), [11, 12]);
        claims.accept(with_window(12, 10, 1_799_999_000));
        assert_eq!(ask(&mut claims, distribution(12, 5_000)).proof.seq, 11, "a lower report does not move it back");
    }

    /// An account with no proof retained at the checkpoint past its window is answered at the accepted one, which
    /// pays from its own window's end, as before.
    #[test]
    fn with_no_proof_at_the_past_window_the_accepted_one_answers() {
        let mut claims = Claims::default();
        Claims::keep(&mut claims.distributions, Some(distribution(12, 5_000)), STAKER);
        claims.accept(with_window(12, 10, 1_799_999_000));
        let answer = ask(&mut claims, distribution(13, 5_000));
        assert_eq!((answer.proof.seq, answer.payable_from, answer.later.is_none()), (12, Some(1_800_000_012), true));
    }
}
