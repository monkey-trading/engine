//! Chain access the checkpoint worker reads and posts through.

use alloy::primitives::{B256, U256};
use anyhow::{Context, ensure};
use engine_core::types::{AccountId, Millis};
use engine_core::{Engine, Fixed};

use crate::checkpoints::{
    APPROVAL_PAGE_SIZE, AcceptedCheckpoint, ApprovalId, ApprovalStatus, CheckpointTimes, LifecycleEvidence,
    Observation, VaultState, View,
};
use crate::log::Checkpoint;

/// The release the vault names as holding the enclave's keys, and the generation it named it in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CurrentRelease {
    /// `keccak256` of the launch measurement and the config hash; zero before governance names one, and
    /// once an installation ends the drawn turns, until governance names one.
    pub id: [u8; 32],
    /// Raised by every change of the current release.
    pub generation: u64,
}

/// The operator an election replaced and the handover data its candidacy registered, as the vault's
/// registry recorded when the election was made: the elected successor reads this to find the
/// incumbent's handover endpoint and archive hostname.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HandoverSource {
    pub candidate: engine_core::types::AccountId,
    pub release: [u8; 32],
    pub api_hostname: String,
    pub handover_endpoint: String,
}

/// One of a turn's assignments, as the schedule records it: the turn, its position in the turn's order,
/// the member it names, and whether a promotion or a skip made it rather than the draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Assigned {
    pub turn: u64,
    pub position: u16,
    pub candidate: AccountId,
    pub reassigned: bool,
}

/// The daily turn a schedule the vault's registry names had drawn as in effect at a time, as a
/// finalized block reads it: the member, the release its candidacy holds at that block, the generation
/// the schedule fixed for the turn, and the member the turn takes over from, whose handover endpoint
/// the successor connects to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScheduledTurn {
    pub turn: u64,
    /// When the turn starts, in milliseconds.
    pub boundary: Millis,
    pub candidate: AccountId,
    pub admin_key: AccountId,
    /// The PQ key id of the admin key's ML-DSA-65 key, as the member's candidacy registers it beside the address.
    pub admin_pq_key_id: B256,
    pub release: [u8; 32],
    pub generation: u64,
    /// The rotation set the turn was drawn from.
    pub set: u32,
    /// The operator the turn takes over from, unless it is the member itself.
    pub source: Option<HandoverSource>,
}

/// The operator the vault's registry names in effect at a finalized block while rotation is off,
/// when only the timelock's `installOperator` seats another, and when it was seated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RegistryOperator {
    pub admin_key: AccountId,
    /// The PQ key id of the admin key's ML-DSA-65 key, which a registry that pairs its admin keys names beside it.
    pub admin_pq_key_id: Option<B256>,
    /// The block time the registry seated it, in milliseconds.
    pub since: Millis,
}

impl RegistryOperator {
    /// This operator's key, when `engine`'s log does not yet hand over to it as the registry has it
    /// seated and its staking scan has not passed the seating: the scan's frontier time, before which
    /// every registry event has been mirrored, is no later than the seating's. The log does not when
    /// it records another key, or records this one with a signed rotation to another pending, or from
    /// `V88` an election waiting to take effect that names another, which the seating then
    /// supersedes. The log may already hold the installation, whose handover then waits out its
    /// notice; an earlier installation of the same key tells nothing, since the timelock may install
    /// a key again. A log whose scan records no frontier time cannot tell, and reads as scanned. A log recording
    /// the address with another ML-DSA-65 key records another key, and a rotation or an election to the address with
    /// another ML-DSA-65 key is to another key (`seats`).
    pub(crate) fn unscanned(self, engine: &Engine) -> Option<AccountId> {
        let frontier = engine.staking().and_then(|staking| staking.completed_through).and_then(|through| through.time);
        let recorded = engine.operator().is_some_and(|operator| self.seats(operator.address, operator.pq_key_id));
        let superseded =
            engine.operator_bounds().rotation.is_some_and(|rotation| !self.seats(rotation.address, rotation.pq_key_id))
                || engine.awaited_election_pairs().any(|(key, pq_key_id)| !self.seats(key, pq_key_id));
        (frontier.is_some_and(|time| self.since >= time) && (!recorded || superseded)).then_some(self.admin_key)
    }

    /// Whether it seats `address`, paired with `pq_key_id`: the address, and the ML-DSA-65 key id where both name
    /// one, so a log or config naming none, or a registry naming none, compares the address alone.
    pub(crate) fn seats(self, address: AccountId, pq_key_id: Option<B256>) -> bool {
        address == self.admin_key && pq_key_id.zip(self.admin_pq_key_id).is_none_or(|(named, seated)| named == seated)
    }

    /// Whether it seats exactly the pair `address` and `pq_key_id`, an ML-DSA-65 key id included: an installation
    /// that moves the recorded address to another ML-DSA-65 key.
    pub(crate) fn seats_pair(self, address: AccountId, pq_key_id: Option<B256>) -> bool {
        self.admin_pq_key_id.is_some() && (self.admin_key, self.admin_pq_key_id) == (address, pq_key_id)
    }
}

/// Chain access, kept separate from the authorized enclave signer lifecycle.
pub(crate) trait CheckpointChain: Send + Sync {
    /// Reads the authenticated crash-recovery reservation without persisted mutation, none for a superseded one.
    /// Error cases:
    /// - the existing submission record is malformed or unauthorized
    fn reserved_checkpoint(&self) -> anyhow::Result<Option<Checkpoint>> {
        Ok(None)
    }

    /// The checkpoint store's interval cap as this client was given it, `None` with none given.
    fn max_interval(&self) -> Option<u64> {
        None
    }

    /// Reads the authorized signer, latest checkpoint, and collateral from one block.
    /// Error cases:
    /// - an RPC call fails, decodes incorrectly, or serves another chain
    async fn state(&self, view: View) -> anyhow::Result<VaultState>;
    /// Reads lifecycle metadata together with collateral at one canonical block.
    /// Error cases:
    /// - the state read fails or the approval page exceeds its bounded size
    async fn observe(&self, view: View, approvals: &[ApprovalId]) -> anyhow::Result<Observation> {
        ensure!(approvals.len() <= APPROVAL_PAGE_SIZE, "approval query exceeds page size");
        Ok(Observation { view, state: self.state(view).await?, lifecycle: None })
    }

    /// Whether a claim can prove against the vault's checkpoint `seq` at `at`'s block: one recorded
    /// in the signer epoch in force, whose signer is not retired. An adapter that reads no signer
    /// history has only the current epoch's checkpoints to answer for.
    /// Error cases:
    /// - the checkpoint's epoch cannot be read at that block
    async fn claims_open(&self, at: &Observation, seq: u64) -> anyhow::Result<bool> {
        let _ = seq;
        Ok(!at.state.signer_retired())
    }

    /// Authenticates accepted identities against the already sampled canonical observation.
    /// Error cases:
    /// - historical metadata is unavailable or the requested page exceeds its bound
    async fn accepted_checkpoints(
        &self,
        at: &Observation,
        sequences: &[u64],
    ) -> anyhow::Result<Vec<AcceptedCheckpoint>> {
        ensure!(sequences.len() <= APPROVAL_PAGE_SIZE, "checkpoint authority query exceeds page size");
        ensure!(at.view == View::Finalized, "historical authority requires a finalized observation");
        sequences
            .iter()
            .map(|seq| {
                let (accepted, root) = at.state.checkpoint.as_ref().context("vault has no accepted checkpoint")?;
                ensure!(seq == accepted, "adapter cannot authenticate historical checkpoint authorities");
                Ok(AcceptedCheckpoint {
                    seq: *seq,
                    root: root.clone(),
                    signer: at.state.signer,
                    signer_epoch: at.lifecycle.as_ref().map_or(1, |evidence| evidence.signer_epoch),
                })
            })
            .collect()
    }

    /// The times of the checkpoints at `seqs` the vault's checkpoint store holds at the block of `at`, in query
    /// order, none for a seq it holds no checkpoint at. An adapter with no store has none.
    /// Error cases:
    /// - the block was orphaned, or a read or its decoding fails
    async fn checkpoint_times(&self, at: &LifecycleEvidence, seqs: &[u64]) -> anyhow::Result<Vec<CheckpointTimes>> {
        let _ = (at, seqs);
        Ok(Vec::new())
    }

    /// When the challenge window of the vault's checkpoint `seq` ends at `at`'s block, from which a claim proven
    /// against it pays; none from an adapter with no store.
    /// Error cases:
    /// - the read or its decoding fails, or the store holds no checkpoint at `seq`
    async fn payable_from(&self, at: &Observation, seq: u64) -> anyhow::Result<Option<u64>> {
        let _ = (at, seq);
        Ok(None)
    }

    /// The seq of the checkpoint the vault's exit proves against at `at`'s block: `exitSeq` once the exit has started,
    /// before it the checkpoint store's `latestPastWindow`, the latest settled checkpoint; none when no checkpoint is
    /// settled, or from an adapter with no store.
    /// Error cases:
    /// - the read or its decoding fails
    async fn exit_checkpoint(&self, at: &Observation) -> anyhow::Result<Option<u64>> {
        let _ = at;
        Ok(None)
    }

    /// Reads nonce use for one bounded page of approvals, in query order, at the block of earlier
    /// finalized evidence, so the worker sweeps further pages without sampling a block for each.
    /// Error cases:
    /// - the page exceeds its bound, the block was orphaned, or the adapter cannot read past blocks
    async fn claims(&self, at: &LifecycleEvidence, approvals: &[ApprovalId]) -> anyhow::Result<Vec<ApprovalStatus>> {
        let _ = (at, approvals);
        anyhow::bail!("adapter cannot read nonce use at an earlier block")
    }

    /// Reads the vault's running deposit total through its first `count` deposits, at the already
    /// sampled finalized block, so a ledger can be compared with exactly the deposits it credited.
    /// Error cases:
    /// - `count` exceeds the observed deposits, or the adapter cannot read a past total
    async fn deposited_through(&self, at: &Observation, count: u64) -> anyhow::Result<Fixed> {
        ensure!(at.view == View::Finalized, "deposit totals require a finalized observation");
        ensure!(count == at.state.deposits, "adapter cannot read a past deposit total");
        Ok(at.state.deposited)
    }

    /// Reads immutable signer epochs at the already pinned finalized block, in query order.
    /// Error cases:
    /// - the adapter cannot authenticate an epoch, or the query exceeds its work bound
    async fn epoch_signers(
        &self,
        at: &Observation,
        epochs: &[u64],
    ) -> anyhow::Result<Vec<engine_core::types::AccountId>> {
        ensure!(epochs.len() <= APPROVAL_PAGE_SIZE, "signer epoch query exceeds page size");
        ensure!(at.view == View::Finalized, "signer history requires a finalized observation");
        let evidence = at.lifecycle.as_ref().context("signer history requires canonical lifecycle evidence")?;
        epochs
            .iter()
            .map(|epoch| {
                ensure!(*epoch == evidence.signer_epoch, "adapter cannot authenticate retired signer epochs");
                Ok(evidence.signer)
            })
            .collect()
    }

    /// Reads each epoch's PQ key id at the already pinned finalized block, in query order: zero for an
    /// epoch the vault records no ML-DSA key for.
    /// Error cases:
    /// - the adapter reads no PQ key ids, or the query exceeds its work bound
    async fn epoch_pq_ids(&self, at: &Observation, epochs: &[u64]) -> anyhow::Result<Vec<[u8; 32]>> {
        let _ = (at, epochs);
        anyhow::bail!("this checkpoint chain reads no PQ key ids")
    }

    /// Reads the signer epoch the vault recorded each of `sequences` under at the already pinned finalized
    /// block, in query order: zero for a seq it took no checkpoint at.
    /// Error cases:
    /// - the adapter reads no checkpoint epochs, or the query exceeds its work bound
    async fn checkpoint_epochs(&self, at: &Observation, sequences: &[u64]) -> anyhow::Result<Vec<u64>> {
        let _ = (at, sequences);
        anyhow::bail!("this checkpoint chain reads no checkpoint epochs")
    }

    /// What the checkpoint store keeps at `seq`, at the already pinned finalized block: every field, all zero, with no
    /// signer, for a seq it took no checkpoint at.
    /// Error cases:
    /// - the observation is not finalized and pinned, the read fails, or the chain reads no checkpoint store
    async fn stored_checkpoint(
        &self,
        at: &Observation,
        seq: u64,
    ) -> anyhow::Result<crate::checkpoints::store::StoredCheckpoint> {
        let _ = (at, seq);
        anyhow::bail!("this checkpoint chain reads no checkpoint store")
    }

    /// Relays a signed checkpoint. Receipt loss is safe: the next state read detects the post.
    /// Error cases:
    /// - submission fails, times out, or reverts
    async fn post(&self, checkpoint: &Checkpoint) -> anyhow::Result<()>;

    /// The release the vault names as holding the enclave's keys, and its generation, at the already
    /// pinned finalized block.
    /// Error cases:
    /// - the observation is not finalized and pinned, the read fails, or the chain reads no releases
    async fn current_release(&self, at: &Observation) -> anyhow::Result<CurrentRelease> {
        let _ = at;
        anyhow::bail!("this checkpoint chain reads no releases")
    }

    /// Whether the vault's exit, against the latest checkpoint past its challenge window, has started, after which no
    /// checkpoint can be posted. Error cases: the chain cannot be read; a chain with no exit reads `false`.
    async fn exit_started(&self) -> anyhow::Result<bool> {
        Ok(false)
    }

    /// The strikes the vault's checkpoint store recorded from block `from`, or from shortly before the latest block
    /// when it is none, over at most `span` blocks, and the block to read from next (`strikes::Strikes`). A chain with
    /// no store records none.
    /// Error cases:
    /// - the chain cannot be read, or a strike's log does not decode
    async fn strikes(&self, from: Option<u64>, _span: u64) -> anyhow::Result<crate::checkpoints::strikes::Strikes> {
        Ok(crate::checkpoints::strikes::Strikes { found: Vec::new(), next: from.unwrap_or(0) })
    }

    /// The vault's record of a strike that took a signer out (`strikes::Retired`), with its epoch and the vault's
    /// signer now, at the latest block; none while it records none, or on a chain with no store.
    /// Error cases:
    /// - the chain cannot be read
    async fn retired(&self) -> anyhow::Result<Option<crate::checkpoints::strikes::Retired>> {
        Ok(None)
    }

    /// The relayer's balance in wei at a block the custody providers agree is final, or `None` when
    /// this chain does not watch it.
    /// Error cases:
    /// - the custody providers have no quorum on it
    async fn relayer_balance(&self) -> anyhow::Result<Option<U256>> {
        Ok(None)
    }

    /// Whether this chain can read the vault's folded release; false for stand-in chains.
    fn reads_release_fold(&self) -> bool {
        false
    }

    /// The release the vault's generation has folded, at the already pinned finalized observation.
    /// Error cases: the observation is not finalized and pinned, the read fails, or the chain
    /// reads no releases
    async fn synced_release(&self, at: &Observation) -> anyhow::Result<[u8; 32]> {
        let _ = at;
        anyhow::bail!("this checkpoint chain reads no release generation")
    }

    /// Whether the operator registry the vault follows has rotation on, at the latest block. Error
    /// cases: the chain cannot be read; a chain with no registry reads `false`.
    async fn rotation_enabled(&self) -> anyhow::Result<bool> {
        Ok(false)
    }

    /// Whether the registry has rotation on at the already pinned finalized observation, the state the
    /// vault's current release was read at. Error cases: the observation is not finalized and pinned,
    /// or the chain cannot be read; a chain with no registry reads `false`.
    async fn rotation_enabled_at(&self, at: &Observation) -> anyhow::Result<bool> {
        let _ = at;
        Ok(false)
    }

    /// The handover source the vault's registry recorded when the election in effect was made: the
    /// operator it replaced and the handover endpoint its candidacy registered, which the elected
    /// successor connects to for the keys. Error cases: the chain cannot be read, or it reads no
    /// registry.
    async fn handover_source(&self) -> anyhow::Result<HandoverSource> {
        anyhow::bail!("this checkpoint chain reads no registry")
    }

    /// The API hostname the candidate the registry names as the operator in effect registered.
    /// Error cases: the chain cannot be read, or it reads no registry.
    async fn operator_hostname(&self) -> anyhow::Result<String> {
        anyhow::bail!("this checkpoint chain reads no registry")
    }

    /// `operator_hostname` at the already pinned finalized block.
    /// Error cases: the observation is not finalized and pinned, the chain cannot be read, or it
    /// reads no registry
    async fn operator_hostname_at(&self, at: &Observation) -> anyhow::Result<String> {
        let _ = at;
        anyhow::bail!("this checkpoint chain reads no registry")
    }

    /// The API hostname `candidate` registered, at the already pinned finalized block.
    /// Error cases: as `operator_hostname_at`
    async fn candidate_hostname_at(&self, at: &Observation, candidate: AccountId) -> anyhow::Result<String> {
        let _ = (at, candidate);
        anyhow::bail!("this checkpoint chain reads no registry")
    }

    /// The drawn turn whose boundary is the latest at or before `now_ms`, in the schedule the vault's
    /// registry names, at the already pinned finalized observation; `None` when the registry names no
    /// schedule, no such turn is drawn, or the registry installed an operator after that turn ended,
    /// which ends the turns (`rotationState`, whatever candidate it installed). A chain with no
    /// schedule reads `None`.
    /// Error cases: the observation is not finalized and pinned, or the chain cannot be read
    async fn scheduled_turn(&self, at: &Observation, now_ms: Millis) -> anyhow::Result<Option<ScheduledTurn>> {
        let _ = (at, now_ms);
        Ok(None)
    }

    /// The distinct members of drawn turn `turn`'s order, from its first position on, each with what
    /// its candidacy registered, at the already pinned finalized observation: whom the operator's node
    /// asks for the log check, in that order. Empty when the turn was not drawn.
    /// Error cases: the observation is not finalized and pinned, or the chain cannot be read; a chain
    /// with no schedule cannot answer
    async fn turn_order(&self, at: &Observation, turn: u64) -> anyhow::Result<Vec<HandoverSource>> {
        let _ = (at, turn);
        anyhow::bail!("this checkpoint chain reads no schedule")
    }

    /// Every assignment of each of `turns` in which a promotion or a skip followed the draw, the draw's
    /// included, in the schedule the vault's registry names, at the latest block: a promoted or
    /// skipped-to member sequences before the log mirrors its assignment, which finality holds back.
    /// A turn its draw alone holds gives none, and a registry with no schedule none.
    /// Error cases: the chain cannot be read; a chain with no registry cannot answer
    async fn reassignments(&self, turns: std::ops::Range<u64>) -> anyhow::Result<Vec<Assigned>> {
        let _ = turns;
        anyhow::bail!("this checkpoint chain reads no schedule")
    }

    /// `candidate`'s handover data as its candidacy registered it, at the already pinned finalized
    /// observation: where the member a promotion named in a turn hands its keys over from (#595). A
    /// chain with no registry reads `None`.
    /// Error cases: the observation is not finalized and pinned, or the chain cannot be read
    async fn handover_source_at(
        &self,
        at: &Observation,
        candidate: AccountId,
    ) -> anyhow::Result<Option<HandoverSource>> {
        let _ = (at, candidate);
        Ok(None)
    }

    /// The members of drawn turn `turn`'s assignments before its latest, in the order they were made,
    /// each with what its candidacy registered, at the already pinned finalized observation: a member
    /// that took the keys before a skip passed it holds them until a later member takes them. Empty
    /// when the draw alone assigned the turn; a chain with no schedule reads none.
    /// Error cases: the observation is not finalized and pinned, or the chain cannot be read
    async fn superseded_members(&self, at: &Observation, turn: u64) -> anyhow::Result<Vec<HandoverSource>> {
        let _ = (at, turn);
        Ok(Vec::new())
    }
}
