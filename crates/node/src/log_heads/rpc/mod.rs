//! The LogHeads chain access: posts through the checkpoint endpoint under the poster's own
//! relayer, reads through the custody RPC quorum. The posting endpoint is the operator's to run;
//! the reads are strict-majority, so the host running one endpoint cannot forge a head.

use std::future::IntoFuture;
use std::sync::Arc;
use std::time::Duration;

use alloy::eips::BlockNumberOrTag;
use alloy::primitives::{Address, B256, U64};
use alloy::rpc::client::RpcClient;
use alloy::rpc::types::TransactionRequest;
use alloy::sol;
use alloy::sol_types::SolCall;
use alloy::transports::http::reqwest::redirect::Policy;
use alloy::transports::http::reqwest::{Certificate, Client};
use anyhow::{Context, anyhow, ensure};
use tokio::time::timeout;
use tracing::{info, warn};

use super::submission::{Reserve, SubmissionStore};
use super::{HEAD_GAS_FLOOR, Head, HeadV2, HeadsChain, PostOutcome, TurnHeads, is_v2_head_call};
use crate::config::{CheckpointSection, LogHeadsSection, redact};
use crate::custody::VaultReader;
use crate::custody::{Quorum, QuorumBlock, VaultRpc};
use crate::liveness::chain::LivenessDomain;
use crate::log::CheckpointDomain;
use crate::standby_key::chain::StandbyDomain;
use crate::tee::HybridSignature;

// The LogHeads contract's ABI, as `contracts/src/LogHeads.sol` declares it, and the vault's signer
// history, as `contracts/src/Vault.sol` declares it.
sol! {
    function post(uint64 seq, bytes32 link, uint64 parentSeq, bytes32 parentLink, bytes signature, bytes pqSignature) external;
    function heads(uint64 epoch) external view returns (uint64 seq, bytes32 link, uint64 signedAt, uint64 boundBlock, uint64 postedAt);
    function signerAtEpoch(uint64 epoch) external view returns (address signer);
}

/// The vault's current signer epoch and its newest posted head, read through the custody RPC
/// quorum at a strict-majority agreed latest block (`Quorum::posted_head`) — never at the custody
/// finality tag, whose lag would silently extend the rollback-detection window.
/// Error cases:
/// - identity admission or the quorum read fails
pub(crate) async fn posted<R: VaultReader + Sync>(
    quorum: &Quorum<R>,
    contract: Address,
    chain_id: u64,
) -> anyhow::Result<(u64, Option<Head>)> {
    let identity = quorum.identity().await?;
    ensure!(identity.chain_id == chain_id, "the custody quorum serves another chain");
    ensure!(identity.token.is_some(), "no vault answers on the custody quorum's chain");
    let (posted, _) = quorum.posted_head(contract).await?;
    Ok((posted.epoch, posted.head.map(|(seq, link)| Head { seq, link })))
}

/// What startup checks the log against, all read at one quorum-agreed block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StartupHeads {
    /// The vault's current signer epoch.
    pub epoch: u64,
    /// The current epoch's posted head: the parent the poster's first post names.
    pub current: Option<Head>,
    /// The newest head the chain holds over this log for the starting key, with the epoch that
    /// posted it: the current epoch's or, while it holds none, the newest of the earlier epochs
    /// that key signed back to the first epoch another key signed.
    pub newest: Option<(u64, Head)>,
}

/// `posted`, and, while the current epoch holds no head and `signer` is its signer, the walk back
/// through the epochs before it while `signer` signed them, to the newest head one holds, all at the
/// agreed block: `setSigner` starts a new, empty epoch even when it reinstalls the same key, whose
/// earlier heads still bind this log. Each step is a vault signer change, so the walk is as long as
/// that key's unbroken run of epochs. The newest is checked under `key`, the signer's ML-DSA key
/// (`pq::start_check`).
/// Error cases:
/// - identity admission or a quorum read fails, or an answer does not decode, or as `pq::start_check`
pub(crate) async fn startup_heads<R: VaultReader + Send + Sync>(
    quorum: &Quorum<R>,
    (contract, vault): (Address, Address),
    (signer, key): (Address, Option<&engine_wire::PqPublicKey>),
    chain_id: u64,
) -> anyhow::Result<StartupHeads> {
    let identity = quorum.identity().await?;
    ensure!(identity.chain_id == chain_id, "the custody quorum serves another chain");
    ensure!(identity.token.is_some(), "no vault answers on the custody quorum's chain");
    let (posted, at) = quorum.posted_head(contract).await?;
    let signer_at = |epoch| async move {
        let out = quorum.call_as("signer_at_epoch", at, vault, signerAtEpochCall { epoch }.abi_encode().into()).await?;
        signerAtEpochCall::abi_decode_returns(&out).context("decoding the vault's signer at an epoch")
    };
    let current = posted.head.map(|(seq, link)| Head { seq, link });
    let (mut newest, mut epoch) = (current.map(|head| (posted.epoch, head)), posted.epoch);
    if newest.is_none() && signer_at(epoch).await? == signer {
        while newest.is_none() && epoch > 1 {
            epoch -= 1;
            if signer_at(epoch).await? != signer {
                break;
            }
            let out = quorum.call_as("earlier_log_head", at, contract, headsCall { epoch }.abi_encode().into()).await?;
            let held = headsCall::abi_decode_returns(&out).context("decoding an earlier epoch's log head")?;
            // Seq 0 is the unattested empty log, as in the current epoch's read.
            newest = (held.seq > 0).then_some((epoch, Head { seq: held.seq, link: held.link }));
        }
    }
    let newest = super::pq::start_check(&QuorumBlock::at(quorum, at).await?, (contract, vault), newest, key).await?;
    Ok(StartupHeads { epoch: posted.epoch, current, newest })
}

/// What a post's gas limit adds to its estimate; an estimate is exact only for the state it ran on.
const POST_GAS_MARGIN_DIVISOR: u64 = 4;

pub(crate) struct HeadsRpc {
    client: RpcClient,
    /// The endpoint URL and key in every form, kept only to scrub them from errors.
    redactions: Vec<String>,
    domain: CheckpointDomain,
    contract: Address,
    relayer: Address,
    timeout: Duration,
    /// The posting interval: twice it bounds the in-memory wait on a pending send before its
    /// stored hash is reconciled against the chain.
    interval: Duration,
    /// When this process last stored a pending send's hash: the monotonic deadline the wait is
    /// bounded by. `None` — a reservation persisted by a previous run, or planted by the host —
    /// reconciles at once; the persisted `stored_at` is a hint, never the bound.
    pending_since: std::sync::Mutex<Option<std::time::Instant>>,
    /// The heartbeat interval of the turn the last read found naming the operator: a pending v2
    /// send waits at most that long, since the heads are the operator's heartbeat.
    heartbeat: std::sync::Mutex<Option<Duration>>,
    submissions: SubmissionStore,
    /// One permit: held by the reservation operation on the blocking pool, until it completes even
    /// after its caller's bound elapses, so a stalled file holds one worker, never one per attempt.
    store_slot: Arc<tokio::sync::Semaphore>,
    quorum: Arc<Quorum<VaultRpc>>,
    /// The registry and schedule the vault names, which it names once, read at the first turn read.
    liveness: std::sync::OnceLock<LivenessDomain>,
}

impl HeadsRpc {
    /// Builds clients without accessing the network; existing nonce storage is parsed and checked.
    /// Error cases:
    /// - the URL, certificates, or client cannot be built, or an existing reservation is invalid
    pub(crate) fn new(
        checkpoints: &CheckpointSection,
        cfg: &LogHeadsSection,
        domain: CheckpointDomain,
        log_dir: &std::path::Path,
        quorum: Arc<Quorum<VaultRpc>>,
    ) -> anyhow::Result<Self> {
        let url = checkpoints.rpc_url.expose()?;
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|cert| Certificate::from_der(cert))
            .collect::<Result<Vec<_>, _>>()?;
        let http = Client::builder()
            .user_agent(concat!("engine-log-heads/", env!("CARGO_PKG_VERSION")))
            .tls_certs_only(roots)
            // A redirect would leave the origin the attested config fixes, carrying the key with it.
            .redirect(Policy::none())
            .build()?;
        Ok(Self {
            client: RpcClient::new_http_with_client(http, url),
            redactions: checkpoints.rpc_url.redactions()?,
            domain,
            contract: cfg.contract,
            relayer: cfg.relayer,
            timeout: checkpoints.rpc_timeout,
            interval: cfg.interval,
            pending_since: std::sync::Mutex::new(None),
            heartbeat: std::sync::Mutex::new(None),
            submissions: SubmissionStore::pending(log_dir, cfg.relayer, cfg.contract, domain.chain_id)?,
            store_slot: Arc::new(tokio::sync::Semaphore::new(1)),
            quorum,
            liveness: std::sync::OnceLock::new(),
        })
    }

    /// `startup_heads` for this deployment's contract, vault, and chain.
    /// Error cases:
    /// - as `startup_heads`
    pub(crate) async fn startup_heads(
        &self,
        signer: Address,
        key: Option<&engine_wire::PqPublicKey>,
    ) -> anyhow::Result<StartupHeads> {
        let vault = Address::from(self.domain.vault.0);
        startup_heads(&self.quorum, (self.contract, vault), (signer, key), self.domain.chain_id).await
    }

    /// Bounds requests and redacts transport credentials from their errors.
    /// Error cases:
    /// - transport failure or timeout
    async fn deadline<T, E>(&self, future: impl IntoFuture<Output = Result<T, E>>) -> anyhow::Result<T>
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        match timeout(self.timeout, future.into_future()).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => {
                Err(anyhow::anyhow!("log-head RPC failed: {}", redact(&error.to_string(), &self.redactions)))
            }
            Err(_) => Err(anyhow::anyhow!("log-head RPC timed out")),
        }
    }

    /// The relayer's transaction count at `tag`.
    /// Error cases:
    /// - the RPC fails, times out, or returns a malformed quantity
    async fn relayer_nonce(&self, tag: BlockNumberOrTag) -> anyhow::Result<u64> {
        let nonce: U64 = self.deadline(self.client.request("eth_getTransactionCount", (self.relayer, tag))).await?;
        Ok(nonce.to())
    }

    /// Whether the relayer's transaction is known to the endpoint: a stored hash is a hint, not
    /// proof — a send the endpoint dropped, or one the host fabricated in the unauthenticated
    /// reservation file, lookup-misses and is replaced on the next send.
    /// Error cases:
    /// - the RPC fails or times out
    async fn transaction_known(&self, hash: B256) -> anyhow::Result<bool> {
        let found: Option<serde_json::Value> =
            self.deadline(self.client.request("eth_getTransactionByHash", (hash,))).await?;
        Ok(found.is_some())
    }

    /// Adds the gas margin to the endpoint's estimate, and never less than `floor`.
    /// Error cases:
    /// - the estimate fails or times out
    async fn with_gas(&self, tx: TransactionRequest, floor: u64) -> anyhow::Result<TransactionRequest> {
        let estimate: U64 = self.deadline(self.client.request("eth_estimateGas", (tx.clone(),))).await?;
        let estimate: u64 = estimate.to();
        let gas = estimate.saturating_add(estimate / POST_GAS_MARGIN_DIVISOR).max(floor);
        Ok(TransactionRequest { gas: Some(gas), ..tx })
    }

    /// The pending send's own call, as the reservation holds it: rebroadcasting it repeats that call at its
    /// nonce, never a newer head. A known pending v1 head is rebroadcast until it mines or the endpoint drops
    /// it (the dropped case reconciles at once, see `pending_due`); a pending v2 head is replaced instead (see
    /// `send`). The endpoint fills the gas price and the poster re-estimates the gas limit on each send, so
    /// relaying it again is the same call at the same nonce: the identical transaction when neither moved,
    /// else a same-nonce replacement.
    fn rebroadcast_request(&self, pending: &super::submission::Reservation) -> anyhow::Result<TransactionRequest> {
        rebroadcast_call(self.contract, self.relayer, self.domain.chain_id, pending)
    }

    /// Whether a pending send may keep waiting or must reconcile now, by the in-memory deadline: twice
    /// the posting interval for a v1 head, one heartbeat interval for a v2 one (`heartbeat`).
    fn pending_action(&self, heartbeat: bool) -> bool {
        let interval = self.heartbeat.lock().expect("heartbeat lock poisoned").filter(|_| heartbeat);
        let since = self.pending_since.lock().expect("pending-since lock poisoned");
        pending_due(*since, interval.unwrap_or(self.interval.saturating_mul(2)))
    }

    /// Persists the reservation on the blocking-pool worker, bounded by `timeout`. The store's
    /// lock is taken inside the worker and held until the write completes: a caller that times
    /// out abandons the wait, never the lock, so a stalled writer keeps exclusive access, and a
    /// retry while it is outstanding is refused rather than queued behind it.
    /// Error cases:
    /// - an earlier operation is still outstanding, the bound elapses, or the write fails
    async fn persist_update(&self, reservation: super::submission::Reservation) -> anyhow::Result<()> {
        let store = self.submissions.clone();
        bounded_store(&self.store_slot, self.timeout, move || store.update(&reservation)).await
    }
}

/// Whether a pending send's wait has run out: a send this process made waits out the bound from
/// when it was stored; a reservation this process has not sent (persisted by an earlier run, or
/// planted by the host) reconciles immediately. The monotonic in-memory clock, never the
/// host-written `stored_at`, is the bound.
fn pending_due(since: Option<std::time::Instant>, bound: Duration) -> bool {
    since.is_none_or(|sent_at| sent_at.elapsed() >= bound)
}

/// Runs one reservation-store operation on the blocking-pool worker, bounded by `timeout`: the
/// poster loop — and the stall alarm running in it — never waits on a host-held filesystem
/// operation beyond the bound. A timed-out operation still completes in the background, holding
/// `slot`'s one permit until it does; the store's validate-and-replace makes the late write
/// idempotent, and the next attempt reconciles against what it re-reads.
/// Error cases:
/// - an earlier operation is still outstanding, the bound elapses, or the operation fails
async fn bounded_store<T: Send + 'static>(
    slot: &Arc<tokio::sync::Semaphore>,
    timeout: Duration,
    op: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let permit = slot
        .clone()
        .try_acquire_owned()
        .map_err(|_| anyhow!("an earlier reservation IO operation is still outstanding"))?;
    let work = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        op()
    });
    match tokio::time::timeout(timeout, work).await {
        Ok(done) => done.context("the reservation IO worker panicked")?,
        Err(_) => Err(anyhow!("reservation IO did not complete within {timeout:?}")),
    }
}

/// The pending send's own call: the reserved head's bytes at the reserved nonce, whatever newer
/// head this attempt was made for.
/// Error cases:
/// - the reservation holds no call
fn rebroadcast_call(
    contract: Address,
    relayer: Address,
    chain_id: u64,
    pending: &super::submission::Reservation,
) -> anyhow::Result<TransactionRequest> {
    let calldata = pending.calldata.as_ref().context("a pending reservation carries its call")?;
    Ok(raw_call(contract, relayer, chain_id, calldata.to_vec(), pending.nonce))
}

/// `calldata` to `contract` from `relayer` at `nonce`.
fn raw_call(contract: Address, relayer: Address, chain_id: u64, calldata: Vec<u8>, nonce: u64) -> TransactionRequest {
    let tx = TransactionRequest::default().to(contract).from(relayer).nonce(nonce).input(calldata.into());
    TransactionRequest { chain_id: Some(chain_id), ..tx }
}

/// The `post` call of a v1 head extending `parent` (`None` for the first post of the signer epoch) with both
/// halves of its signature.
/// Error cases:
/// - the ECDSA half is not hex, or the ML-DSA half not base64
pub(crate) fn v1_calldata(head: Head, parent: Option<Head>, signature: &HybridSignature) -> anyhow::Result<Vec<u8>> {
    let (parent_seq, parent_link) = parent.map(|parent| (parent.seq, parent.link)).unwrap_or((0, B256::ZERO));
    Ok(postCall {
        seq: head.seq,
        link: head.link,
        parentSeq: parent_seq,
        parentLink: parent_link,
        signature: signature.ecdsa.parse()?,
        pqSignature: super::pq_bytes(&signature.pq)?.into(),
    }
    .abi_encode())
}

impl HeadsChain for HeadsRpc {
    /// The signer epoch and newest posted head, agreed by the custody quorum at one block.
    /// Error cases:
    /// - identity admission or the quorum read fails
    async fn posted(&self) -> anyhow::Result<(u64, Option<Head>)> {
        posted(&self.quorum, self.contract, self.domain.chain_id).await
    }

    /// Relays the v1 call of `head`, `parent` and both halves of `signature` (see `send`).
    /// Error cases:
    /// - as `send`, or a half does not decode
    async fn post(
        &self,
        epoch: u64,
        head: Head,
        parent: Option<Head>,
        signature: &HybridSignature,
    ) -> anyhow::Result<PostOutcome> {
        let calldata = v1_calldata(head, parent, signature)?;
        self.send(epoch, head, parent, &signature.ecdsa, calldata).await
    }

    /// The turn naming the operator, read at the block the posted head is agreed at.
    /// Error cases:
    /// - the quorum is lost or a read fails; `None` also while the vault names no registry or the registry no schedule
    async fn turn(&self) -> anyhow::Result<Option<TurnHeads>> {
        let (_, at) = self.quorum.posted_head(self.contract).await?;
        let block = QuorumBlock::at(&self.quorum, at).await?;
        let domain = match self.liveness.get() {
            Some(domain) => *domain,
            None => {
                // No schedule named yet: no daily turn, so v1 heads go on at the posting interval.
                let vault = Address::from(self.domain.vault.0);
                let Some(standby) = StandbyDomain::at_if_scheduled(&block, self.domain.chain_id, vault).await? else {
                    return Ok(None);
                };
                *self.liveness.get_or_init(|| LivenessDomain { standby, log_heads: self.contract })
            }
        };
        let view = crate::liveness::chain::view(&block, &domain).await?;
        let Some(named) = view.named.filter(|_| view.turn_names_operator()) else { return Ok(None) };
        *self.heartbeat.lock().expect("heartbeat lock poisoned") = Some(view.rule.interval());
        Ok(Some(TurnHeads {
            interval: view.rule.interval(),
            turn: named.turn,
            position: named.position,
            release: view.release,
            generation: named.generation,
            signed_at: view.head.signed_at,
            bound_block: view.head.bound_block,
            block_number: view.number,
            block_hash: view.hash,
            marked_block: view.marked_block,
            set: named.set,
        }))
    }

    /// The verdict on `head` under `key` (`pq::verdict`), at the block the quorum agrees `head` is signer epoch
    /// `epoch`'s newest posted head.
    /// Error cases:
    /// - as `pq::verdict`, or the agreed head is another
    async fn verdict(
        &self,
        epoch: u64,
        head: Head,
        key: Option<&engine_wire::PqPublicKey>,
    ) -> anyhow::Result<super::pq::Verdict> {
        let (posted, at) = self.quorum.posted_head(self.contract).await?;
        ensure!(
            posted.epoch == epoch && posted.head == Some((head.seq, head.link)),
            "the posted log head moved before its ML-DSA half was checked"
        );
        let (vault, block) = (Address::from(self.domain.vault.0), QuorumBlock::at(&self.quorum, at).await?);
        super::pq::verdict(&block, (self.contract, vault), (epoch, head), key).await
    }

    /// Relays a v2 head's `postV2` call as `post` relays a v1 head's.
    /// Error cases:
    /// - as `post`
    async fn post_v2(&self, epoch: u64, head: &HeadV2, signature: &HybridSignature) -> anyhow::Result<PostOutcome> {
        let calldata = head.calldata(&signature.ecdsa, &signature.pq)?;
        self.send(epoch, head.head, head.parent, &signature.ecdsa, calldata).await
    }
}

impl HeadsRpc {
    /// Reserves the relayer nonce durably, then relays the exact signed call `calldata`, a v1 head's or a v2
    /// head's, which carries `head`, `parent` and `signature`, its ECDSA half. A send pending at the outstanding
    /// nonce waits out an in-memory bound — twice the posting interval, or for a v2 head one
    /// heartbeat interval, from when this process stored it, never from the host-written file — then its stored hash is reconciled against the chain:
    /// unknown (dropped, or planted by the host) it is cleared so this or a newer head re-sends at the
    /// nonce; present it is rebroadcast — the reserved head's own call at the same nonce. A v2 head is
    /// fresh for less than the heartbeat interval that wait spans, so its call can no longer land:
    /// this head's call replaces it at the nonce, known or not.
    /// Error cases:
    /// - nonce reservation, the transaction lookup, gas estimation, the submission, or a bounded
    ///   reservation-store operation fails or outruns its bound
    async fn send(
        &self,
        epoch: u64,
        head: Head,
        parent: Option<Head>,
        signature: &str,
        calldata: Vec<u8>,
    ) -> anyhow::Result<PostOutcome> {
        let v2 = is_v2_head_call(&calldata);
        let latest = self.relayer_nonce(BlockNumberOrTag::Latest).await?;
        let now =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs());
        let store = self.submissions.clone();
        let reserve = move || store.reserve(latest, epoch, head, now);
        let mut reservation = match bounded_store(&self.store_slot, self.timeout, reserve).await? {
            Reserve::Pending(_) if !self.pending_action(v2) => return Ok(PostOutcome::Waiting),
            Reserve::Pending(mut pending) => {
                let hash = pending.tx_hash.context("a pending reservation carries its hash")?;
                if pending.calldata.as_ref().is_some_and(|call| is_v2_head_call(call)) {
                    info!(nonce = pending.nonce, %hash, "replacing the pending heartbeat at its nonce with a fresh head");
                } else if pending.calldata.is_some() && self.transaction_known(hash).await? {
                    let tx = self.rebroadcast_request(&pending)?;
                    let tx = self.with_gas(tx, 0).await?;
                    let _: B256 = self.deadline(self.client.request("eth_sendTransaction", (tx,))).await?;
                    *self.pending_since.lock().expect("pending-since lock poisoned") = Some(std::time::Instant::now());
                    pending.stored_at = now;
                    self.persist_update(pending).await?;
                    return Ok(PostOutcome::Waiting);
                } else {
                    warn!(nonce = pending.nonce, %hash,
                        "the stored log-head send is unknown to the endpoint: clearing it to re-send at the nonce");
                }
                // The replacement is the call now being sent: rewrite the record to it, so a
                // later reconciliation rebroadcasts exactly these bytes — never a newer
                // signature against the older head.
                pending.tx_hash = None;
                pending.signature = None;
                pending.calldata = None;
                pending.record_send(epoch, head, parent);
                pending
            }
            Reserve::Nonce(mut reservation) => {
                reservation.record_send(epoch, head, parent);
                reservation
            }
        };
        // The complete call — epoch, head, parent, and signature — is durable before the
        // broadcast: the record never names a nonce in flight without the call that may land at
        // it, whatever a crash in the broadcast window leaves unanswered.
        reservation.signature = Some(signature.to_string());
        reservation.calldata = Some(calldata.clone().into());
        reservation.stored_at = now;
        self.persist_update(reservation.clone()).await?;
        let floor = if v2 { HEAD_GAS_FLOOR } else { 0 };
        let tx = raw_call(self.contract, self.relayer, self.domain.chain_id, calldata, reservation.nonce);
        let tx = self.with_gas(tx, floor).await?;
        let hash: B256 = self.deadline(self.client.request("eth_sendTransaction", (tx,))).await?;
        reservation.tx_hash = Some(hash);
        *self.pending_since.lock().expect("pending-since lock poisoned") = Some(std::time::Instant::now());
        self.persist_update(reservation).await?;
        Ok(PostOutcome::Accepted)
    }
}

#[cfg(test)]
mod tests;
