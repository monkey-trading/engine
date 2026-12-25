//! A fake chain for the poster's tests: the posted head, epoch, and failures the test drives,
//! enforcing the contract's chaining rule (a post must extend the held head of its epoch and
//! beat its seq) so the poster's parent tracking is tested against the rule it answers to, and refusing a
//! post unless both halves of its signature are the test key's over the head's digest, as `LogHeads` refuses
//! a head it verifies, so every poster test holds the poster to signing the pair.

use std::sync::{Arc, Mutex};

use alloy::primitives::{Address, B256};

use crate::log_heads::{Head, HeadV2, HeadsChain, Hold, PostOutcome, TurnHeads};
use crate::tee::{EnclaveKey, HybridSignature};

/// The poster tests' deployment: chain 1, vault 0x0202…02 (`spawn`'s domain).
const CHAIN_ID: u64 = 1;
const VAULT: [u8; 20] = [2; 20];

/// Whether `signature` is the test key's pair over a head of digest `digest`, its ECDSA half bound to its ML-DSA half.
fn signed_by_the_test_key(digest: [u8; 32], signature: &HybridSignature) -> anyhow::Result<()> {
    let key = EnclaveKey::test_key();
    let signer = engine_wire::Signer::hybrid(key.address(), key.pq_public_key().clone());
    crate::log_heads::verify_head_pair(&signer, digest, &signature.ecdsa, &signature.pq)
        .map_err(|e| anyhow::anyhow!("InvalidSigner: the head's pair is not the enclave's: {e:#}"))
}

#[derive(Default)]
struct FakeState {
    epoch: u64,
    /// The chain's held head, and the epoch it belongs to: the contract keeps one head per
    /// signer epoch, so a rotation starts from an empty head even while an older epoch holds one.
    posted: Option<Head>,
    posted_epoch: u64,
    posts: Vec<(u64, Option<Head>, Head)>,
    fail_reads: usize,
    /// Every quorum read the poster made.
    reads: usize,
    /// Sends whose response is lost, as a timeout after broadcasting.
    fail_posts: usize,
    post_attempts: usize,
    /// Answer sends with `Waiting`: a pending reservation inside its bounded wait.
    waiting: bool,
    /// Accept sends without including them: the endpoint acknowledges but the chain head never
    /// advances.
    drop_after_accept: bool,
    /// Accept sends but hold them back from the chain: the endpoint acknowledges, and the quorum
    /// still sees the older head until the test includes them.
    hold: bool,
    /// While set, a turn names the operator: what `turn` answers, its stored signing time and bound
    /// block following the v2 heads posted.
    turn: Option<TurnHeads>,
    posts_v2: Vec<(u64, HeadV2)>,
    /// When each v2 head was posted, by the runtime's clock.
    posted_v2_at: Vec<tokio::time::Instant>,
    /// How long each turn read takes.
    turn_latency: std::time::Duration,
    /// How many turn reads there were.
    turn_reads: usize,
    /// The posted heads, by signer epoch and seq, whose ML-DSA half the fake's check finds forged; every other is
    /// signed.
    forged: std::collections::BTreeSet<(u64, u64)>,
    /// Checks of a head's ML-DSA half that fail to read, and every check made.
    verdict_failures: usize,
    verdicts: usize,
    /// Refuse every v2 send with this error, as an endpoint that cannot pay for gas would.
    fail_v2: Option<String>,
    /// Answer the next v2 sends with `Waiting`, as a send pending at the relayer's nonce would.
    wait_v2: usize,
    /// Each of the next v2 sends finds a member's witness landed first, marking a slot in a block after the newest
    /// a turn read showed.
    witnesses: usize,
    /// How many turn reads after each witness still show the turn as it stood before it, as a quorum whose agreed
    /// block trails the block the send was estimated at; and the turn they show, with the reads left.
    trailing_reads: usize,
    trailing: Option<(TurnHeads, usize)>,
    /// Turn reads that fail.
    fail_turn_reads: usize,
    /// When each v2 send reached the chain, refused or not, by the runtime's clock.
    v2_attempts: Vec<tokio::time::Instant>,
}

/// A chain whose posted head, epoch, and read failures the test drives. `post` enforces the
/// contract's chaining rule — a post must extend the held head of its epoch exactly, and beat its
/// seq — so the poster's parent tracking is tested against the rule it answers to.
#[derive(Clone, Default)]
pub(super) struct FakeChain(Arc<Mutex<FakeState>>);

impl FakeChain {
    pub(super) fn new(posted: Option<Head>) -> Self {
        let chain = Self::default();
        {
            let mut state = chain.0.lock().unwrap();
            state.epoch = 1;
            state.posted = posted;
            state.posted_epoch = 1;
        }
        chain
    }

    pub(super) fn posts(&self) -> Vec<(u64, Head)> {
        self.0.lock().unwrap().posts.iter().map(|(epoch, _, head)| (*epoch, *head)).collect()
    }

    /// The posts with the parent each extended.
    pub(super) fn posts_with_parents(&self) -> Vec<(u64, Option<Head>, Head)> {
        self.0.lock().unwrap().posts.clone()
    }

    pub(super) fn post_attempts(&self) -> usize {
        self.0.lock().unwrap().post_attempts
    }

    pub(super) fn reads(&self) -> usize {
        self.0.lock().unwrap().reads
    }

    /// How many turn reads there were.
    pub(super) fn turn_reads(&self) -> usize {
        self.0.lock().unwrap().turn_reads
    }

    pub(super) fn fail_next_reads(&self, count: usize) {
        self.0.lock().unwrap().fail_reads = count;
    }

    pub(super) fn fail_next_posts(&self, count: usize) {
        self.0.lock().unwrap().fail_posts = count;
    }

    /// Answers every send with `Waiting`, as a pending reconciliation inside its bound would.
    pub(super) fn wait_posts(&self) {
        self.0.lock().unwrap().waiting = true;
    }

    /// Acknowledge every send without advancing the chain head, as an endpoint that drops the
    /// transaction from its mempool after accepting it would.
    pub(super) fn drop_after_accept(&self) {
        self.0.lock().unwrap().drop_after_accept = true;
    }

    /// Acknowledge every send but hold it back from the chain, as slow inclusion would: the
    /// quorum keeps seeing the older head until the test calls `set_posted`.
    pub(super) fn hold_posts(&self) {
        self.0.lock().unwrap().hold = true;
    }

    pub(super) fn set_epoch(&self, epoch: u64) {
        self.0.lock().unwrap().epoch = epoch;
    }

    /// The quorum comes to see `posted` for the current epoch, as inclusion or another relayer's
    /// copy landing would.
    /// The posted head at `seq` of signer epoch `epoch` carries an ML-DSA half that does not verify.
    pub(super) fn forge(&self, epoch: u64, seq: u64) {
        self.0.lock().unwrap().forged.insert((epoch, seq));
    }

    /// The next `count` checks of a posted head's ML-DSA half fail to read.
    pub(super) fn fail_next_verdicts(&self, count: usize) {
        self.0.lock().unwrap().verdict_failures = count;
    }

    /// How many checks of a posted head's ML-DSA half the poster made.
    pub(super) fn verdicts(&self) -> usize {
        self.0.lock().unwrap().verdicts
    }

    pub(super) fn set_posted(&self, posted: Head) {
        let mut state = self.0.lock().unwrap();
        state.posted_epoch = state.epoch;
        state.posted = Some(posted);
    }

    /// Each turn read takes `latency` from now on.
    pub(super) fn slow_turn_reads(&self, latency: std::time::Duration) {
        self.0.lock().unwrap().turn_latency = latency;
    }

    /// Refuses every v2 send from now on.
    pub(super) fn fail_v2_posts(&self) {
        self.refuse_v2_posts_with("the endpoint refused the send");
    }

    /// Refuses every v2 send from now on with `error`.
    pub(super) fn refuse_v2_posts_with(&self, error: &str) {
        self.0.lock().unwrap().fail_v2 = Some(error.to_owned());
    }

    /// The next `reads` turn reads after each witness show the turn as it stood before the witness.
    pub(super) fn trail_turn_reads_after_witnesses(&self, reads: usize) {
        self.0.lock().unwrap().trailing_reads = reads;
    }

    /// The next `count` turn reads fail.
    pub(super) fn fail_next_turn_reads(&self, count: usize) {
        self.0.lock().unwrap().fail_turn_reads = count;
    }

    /// Answers the next `count` v2 sends with `Waiting`, sending nothing.
    pub(super) fn wait_next_v2_posts(&self, count: usize) {
        self.0.lock().unwrap().wait_v2 = count;
    }

    /// Each of the next `count` v2 sends lands after a member's witness, which marks a slot in the block after the
    /// newest a turn read showed, as a `Witness` landing between the poster's read and its post does.
    pub(super) fn witness_before_next_v2_posts(&self, count: usize) {
        self.0.lock().unwrap().witnesses = count;
    }

    /// When each v2 send reached the chain, refused or not.
    pub(super) fn v2_attempts(&self) -> Vec<tokio::time::Instant> {
        self.0.lock().unwrap().v2_attempts.clone()
    }

    /// A turn names the operator from now on, as `turn` reads it.
    pub(super) fn name_turn(&self, turn: TurnHeads) {
        self.0.lock().unwrap().turn = Some(turn);
    }

    /// Changes what the turn read answers.
    pub(super) fn change_turn(&self, change: impl FnOnce(&mut TurnHeads)) {
        change(self.0.lock().unwrap().turn.as_mut().expect("a turn is named"));
    }

    /// The v2 heads posted, with their epochs.
    pub(super) fn posts_v2(&self) -> Vec<(u64, HeadV2)> {
        self.0.lock().unwrap().posts_v2.clone()
    }

    /// When each v2 head was posted, by the runtime's clock.
    pub(super) fn posted_v2_at(&self) -> Vec<tokio::time::Instant> {
        self.0.lock().unwrap().posted_v2_at.clone()
    }

    /// The reorg removes the epoch's head entirely: the quorum sees an empty epoch.
    pub(super) fn clear_posted(&self) {
        self.0.lock().unwrap().posted = None;
    }
}

impl HeadsChain for FakeChain {
    async fn posted(&self) -> anyhow::Result<(u64, Option<Head>)> {
        let mut state = self.0.lock().unwrap();
        state.reads += 1;
        if state.fail_reads > 0 {
            state.fail_reads -= 1;
            anyhow::bail!("transport failed")
        }
        let held = if state.posted_epoch == state.epoch { state.posted } else { None };
        Ok((state.epoch, held))
    }

    async fn post(
        &self,
        epoch: u64,
        head: Head,
        parent: Option<Head>,
        signature: &HybridSignature,
    ) -> anyhow::Result<PostOutcome> {
        let (parent_seq, parent_link) = parent.map_or((0, B256::ZERO), |parent| (parent.seq, parent.link));
        let digest =
            crate::tee::log_head_digest(CHAIN_ID, &VAULT, epoch, head.seq, &head.link.0, parent_seq, &parent_link.0);
        signed_by_the_test_key(digest, signature)?;
        let mut state = self.0.lock().unwrap();
        assert_eq!(epoch, state.epoch, "the signature's epoch must be the chain's current one");
        state.post_attempts += 1;
        if state.fail_posts > 0 {
            state.fail_posts -= 1;
            anyhow::bail!("the send's response never arrived: the transaction may still be broadcast")
        }
        if state.waiting {
            return Ok(PostOutcome::Waiting);
        }
        // The contract's chaining rule: a post must name the held head of its epoch as its parent
        // and beat its seq, or the chain rejects it — a missing or stale parent reverts NotParent.
        if state.posted_epoch == epoch
            && let Some(held) = state.posted
        {
            if parent != Some(held) {
                anyhow::bail!("NotParent: parent {parent:?} does not extend the held head {held:?}");
            }
            if head.seq <= held.seq {
                anyhow::bail!("NotNewer: seq {} does not beat the held seq {}", head.seq, held.seq);
            }
        }
        state.posts.push((epoch, parent, head));
        if !state.drop_after_accept && !state.hold {
            state.posted = Some(head);
            state.posted_epoch = epoch;
        }
        Ok(PostOutcome::Accepted)
    }

    async fn turn(&self) -> anyhow::Result<Option<TurnHeads>> {
        let latency = {
            let mut state = self.0.lock().unwrap();
            state.turn_reads += 1;
            state.turn_latency
        };
        tokio::time::sleep(latency).await;
        let mut state = self.0.lock().unwrap();
        if state.fail_turn_reads > 0 {
            state.fail_turn_reads -= 1;
            anyhow::bail!("the quorum was lost");
        }
        if let Some((before, left)) = state.trailing.as_mut() {
            let before = *before;
            *left -= 1;
            if *left == 0 {
                state.trailing = None;
            }
            return Ok(Some(before));
        }
        Ok(state.turn)
    }

    async fn verdict(
        &self,
        epoch: u64,
        head: Head,
        key: Option<&engine_wire::PqPublicKey>,
    ) -> anyhow::Result<crate::log_heads::pq::Verdict> {
        assert_eq!(key, Some(EnclaveKey::test_key().pq_public_key()), "a head is checked under the poster's own key");
        let mut state = self.0.lock().unwrap();
        state.verdicts += 1;
        if state.verdict_failures > 0 {
            state.verdict_failures -= 1;
            anyhow::bail!("no provider showed the head's log");
        }
        Ok(match state.forged.contains(&(epoch, head.seq)) {
            true => crate::log_heads::pq::Verdict::Forged("its ML-DSA half does not verify".into()),
            false => crate::log_heads::pq::Verdict::Signed,
        })
    }

    async fn post_v2(&self, epoch: u64, head: &HeadV2, signature: &HybridSignature) -> anyhow::Result<PostOutcome> {
        signed_by_the_test_key(head.digest(CHAIN_ID, Address::from(VAULT), epoch), signature)?;
        let mut state = self.0.lock().unwrap();
        anyhow::ensure!(state.turn.is_some(), "UseV1");
        state.v2_attempts.push(tokio::time::Instant::now());
        if state.witnesses > 0 {
            state.witnesses -= 1;
            let reads = state.trailing_reads;
            state.trailing = state.turn.filter(|_| reads > 0).map(|before| (before, reads));
            let turn = state.turn.as_mut().expect("checked above");
            (turn.block_number, turn.marked_block) = (turn.block_number + 1, turn.block_number + 1);
        }
        let turn = state.turn.expect("checked above");
        if let Some(error) = &state.fail_v2 {
            anyhow::bail!("{error}");
        }
        if state.wait_v2 > 0 {
            state.wait_v2 -= 1;
            return Ok(PostOutcome::Waiting);
        }
        let held = head.hold != Hold::Live;
        // `LogHeads.postV2`'s rules: the parent is the held head, the seq newer (a held head may repeat
        // it), a live head newer in signing time, a held head's block newer than the bound one.
        if state.posted_epoch == epoch
            && let Some(stored) = state.posted
        {
            anyhow::ensure!(head.parent == Some(stored), "NotParent");
            anyhow::ensure!(head.head.seq > stored.seq || (held && head.head == stored), "NotNewer");
        }
        if held {
            anyhow::ensure!(head.block_number > turn.bound_block, "BlockNotNewer");
            // As an endpoint reports the revert at the send's estimate: its selector, then its data.
            let (block, marked) = (head.block_number, turn.marked_block);
            anyhow::ensure!(
                block >= marked,
                "execution reverted: custom error 0x8603c52f: BlockBeforeMark({block}, {marked})"
            );
        } else {
            anyhow::ensure!(head.signed_at > turn.signed_at, "SigningTimeNotNewer");
        }
        state.posts_v2.push((epoch, *head));
        state.posted_v2_at.push(tokio::time::Instant::now());
        state.posted = Some(head.head);
        state.posted_epoch = epoch;
        let turn = state.turn.as_mut().expect("checked above");
        (turn.signed_at, turn.bound_block) = (head.signed_at, if held { head.block_number } else { 0 });
        Ok(PostOutcome::Accepted)
    }
}
