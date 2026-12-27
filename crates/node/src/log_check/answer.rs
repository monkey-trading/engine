//! A following member's side of the log check: the checkpoints its replica verified, and
//! the answers it gives on its registered handover endpoint while it follows, which the handover
//! listener takes over while it holds a turn. It attests a statement only when the question is signed,
//! on both halves, by the enclave that signed the checkpoint, under the ML-DSA-65 key its own followers
//! checked for that enclave (`standby::operator_key::held_key`), and its replica verified that checkpoint at
//! the statement's seq with the same link and root, in the turn assignment taken there. Beside its quote,
//! which binds its standby key, the standby key signs the answer, hybrid. It quotes once
//! per question, answering a replay with the evidence it already produced, and at most
//! `QUOTES_PER_MINUTE` times a minute. It serves a few connections at once, each with a short deadline
//! for its question, so an idle connection holds up no other, and a full address share or a full table
//! makes room for a new connection by dropping its oldest that has not asked.

use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Context;
use engine_core::eip712::B256;
use engine_core::types::AccountId;
use engine_wire::{Signer, verify_hybrid};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::timeout;
use tracing::{Instrument, debug, info, info_span, warn};

use crate::config::{NodeConfig, TeeProvider};
use crate::handover::evidence::{self, CollateralCache, Quoting};
use crate::handover::{Evidence, StandbySignature, receive, send};
use crate::liveness::link::slots::{PeerSlot, Silent, SilentPlace, peer_key};
use crate::log::CheckpointDomain;
use crate::log_check::{Answer, Ask, Statement, VerifiedHead, answer_digest, ask_digest, report_data};
use crate::standby::HeldKeys;
use crate::standby::operator_key::held_key;
use crate::standby_key::StandbyKeys;
use crate::tee::Attestor;
use crate::tee::sealing::Platform;

/// How many of the latest checkpoints a replica keeps for its answers: an operator asks about one it
/// wrote minutes before.
const RETAINED: usize = 1024;
/// How long a member waits before binding its endpoint again once the bind failed.
const REBIND: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(5) };
/// How many connections a member serves at once; one past them is closed unanswered, and the operator
/// asks again.
const CONNECTIONS: usize = 8;
/// How many of them one address (an IPv6 /64) may hold, so no single peer keeps the operator's
/// question out.
const PER_PEER: usize = 2;
/// How long a connection waits for the place of the silent one it told to leave.
const EVICTION_WAIT: Duration = Duration::from_millis(500);
/// How many questions' evidence a member keeps to answer a replay with.
const REPLAYS: usize = 64;
/// How many quotes a member produces in a minute, whoever asks.
const QUOTES_PER_MINUTE: usize = 30;
/// How long collateral fetched for a chip and TCB is reused.
const COLLATERAL_REUSE: Duration = Duration::from_secs(600);
/// How long a connection has to send its question, which the operator sends as soon as it connects.
const QUESTION_TIMEOUT: Duration = if cfg!(test) { Duration::from_millis(500) } else { Duration::from_secs(5) };

/// A checkpoint a replica verified: its head, the turn assignment taken when it applied, and the
/// enclave whose signature on it the replica checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Checked {
    pub head: VerifiedHead,
    pub taken: Option<(u64, u16)>,
    pub signer: AccountId,
    /// The first command the replica applied: zero for one that replayed its whole copy, and the one after
    /// a daily snapshot's checkpoint for one that went on from the snapshot.
    pub from: u64,
}

/// The latest checkpoints a member's replica verified, oldest first, shared between the replica that
/// records them and the answers that read them, and kept across the replica's rebuilds.
#[derive(Clone, Debug, Default)]
pub(crate) struct CheckedHeads(Arc<Mutex<VecDeque<Checked>>>);

impl CheckedHeads {
    /// Records a checkpoint the replica verified, dropping one at the same seq or later, which a
    /// rebuilt replica replays again.
    pub(crate) fn record(&self, checked: Checked) {
        let mut heads = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        while heads.back().is_some_and(|last| last.head.seq >= checked.head.seq) {
            heads.pop_back();
        }
        heads.push_back(checked);
        if heads.len() > RETAINED {
            heads.pop_front();
        }
    }

    /// The checkpoint verified at `seq`, if one is retained.
    pub(crate) fn at(&self, seq: u64) -> Option<Checked> {
        let heads = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        heads.iter().rev().find(|checked| checked.head.seq == seq).copied()
    }

    /// The seq of the latest checkpoint verified.
    fn latest(&self) -> Option<u64> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).back().map(|checked| checked.head.seq)
    }
}

/// A member's answers on its handover endpoint.
pub(crate) struct Answering {
    listen: SocketAddr,
    domain: CheckpointDomain,
    provider: TeeProvider,
    processor: Option<String>,
    kds_base: String,
    attestor: Box<dyn Attestor>,
    platform: Platform,
    config_sha256: [u8; 32],
    checked: CheckedHeads,
    /// The ML-DSA-65 key the member's followers checked for the operator, which the questions verify under.
    operator_keys: HeldKeys,
    quoted: AsyncMutex<Quoted>,
    collateral: CollateralCache,
    connections: usize,
    per_peer: usize,
}

/// The evidence a member produced for each recent challenge, with the question and the standby key it
/// bound, and when it last quoted.
#[derive(Default)]
struct Quoted {
    by_nonce: BTreeMap<[u8; 32], (B256, AccountId, Evidence)>,
    order: VecDeque<[u8; 32]>,
    recent: VecDeque<Instant>,
}

impl Quoted {
    /// Counts a quote at `now`.
    /// Error cases:
    /// - `QUOTES_PER_MINUTE` were produced in the last minute
    fn admit(&mut self, now: Instant) -> anyhow::Result<()> {
        while self.recent.front().is_some_and(|at| now.duration_since(*at) >= Duration::from_secs(60)) {
            self.recent.pop_front();
        }
        anyhow::ensure!(
            self.recent.len() < QUOTES_PER_MINUTE,
            "this member has quoted {QUOTES_PER_MINUTE} times this minute"
        );
        self.recent.push_back(now);
        Ok(())
    }

    fn remember(&mut self, nonce: [u8; 32], (digest, standby): (B256, AccountId), evidence: Evidence) {
        self.by_nonce.insert(nonce, (digest, standby, evidence));
        self.order.push_back(nonce);
        if self.order.len() > REPLAYS
            && let Some(oldest) = self.order.pop_front()
        {
            self.by_nonce.remove(&oldest);
        }
    }
}

impl Answering {
    /// The answers `cfg`'s member gives from `checked`, quoting with `attestor` on `platform`, to questions
    /// signed under the key its followers hold in `operator_keys`; `None` without `[tee.sealing.handover]`,
    /// where no operator asks.
    /// Error cases:
    /// - the vault address does not parse
    pub(crate) fn new(
        cfg: &NodeConfig,
        attestor: Box<dyn Attestor>,
        platform: Platform,
        (checked, operator_keys): (CheckedHeads, HeldKeys),
    ) -> anyhow::Result<Option<Self>> {
        let Some(handover) = cfg.tee.sealing.as_ref().and_then(|sealing| sealing.handover.as_ref()) else {
            return Ok(None);
        };
        let domain = CheckpointDomain { chain_id: cfg.custody.chain_id, vault: cfg.custody.vault.parse()? };
        Ok(Some(Self {
            listen: handover.listen,
            domain,
            provider: cfg.tee.provider,
            processor: cfg.tee.processor.clone(),
            kds_base: cfg.tee.kds_base.clone(),
            attestor,
            platform,
            config_sha256: cfg.file_sha256,
            checked,
            operator_keys,
            quoted: AsyncMutex::default(),
            collateral: CollateralCache::new(COLLATERAL_REUSE),
            connections: CONNECTIONS,
            per_peer: PER_PEER,
        }))
    }

    /// Answers each operator that connects, up to `CONNECTIONS` at once and `PER_PEER` from one
    /// address, signing with `standby`, for as long as it runs: a member runs it beside its following, and
    /// drops it, freeing the endpoint and every connection, before it takes a turn. A bind that fails is
    /// tried again.
    pub(crate) async fn run(&self, standby: &StandbyKeys) -> Infallible {
        let mut failed = false;
        let listener = loop {
            match TcpListener::bind(self.listen).await {
                Ok(listener) => break listener,
                Err(e) if failed => debug!(listen = %self.listen, "binding the handover endpoint failed again: {e}"),
                Err(e) => {
                    warn!(listen = %self.listen, "binding the handover endpoint for log checks failed, retrying: {e}");
                    failed = true;
                }
            }
            tokio::time::sleep(REBIND).await;
        };
        info!(listen = %self.listen, "answering log checks while following");
        self.run_on(&listener, standby).await
    }

    /// `run` over `listener`, already bound: a test that holds its endpoint from the moment it picks the address
    /// cannot lose it to another socket before the member binds.
    pub(crate) async fn run_on(&self, listener: &TcpListener, standby: &StandbyKeys) -> Infallible {
        let (mut connection, mut serving) = (0_u64, FuturesUnordered::new());
        let (peers, silent) = (Arc::default(), Silent::default());
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, peer) = match accepted {
                        Ok(accepted) => accepted,
                        Err(e) => {
                            warn!("accepting a log check connection failed: {e}");
                            continue;
                        }
                    };
                    let key = peer_key(peer.ip());
                    let Some((slot, evicted)) = PeerSlot::take_or_evict(&peers, key, self.per_peer, &silent) else {
                        debug!(%peer, "closed a log check connection: its address's {} have asked", self.per_peer);
                        continue;
                    };
                    // A full table: the oldest connection that has not asked yet gives its place up, unless
                    // the address's own oldest just did.
                    let placed = serving.len() < self.connections
                        || (silent.make_room(evicted) && timeout(EVICTION_WAIT, serving.next()).await.is_ok());
                    if !placed {
                        debug!(%peer, "closed a log check connection: {} are being served", serving.len());
                        continue;
                    }
                    connection += 1;
                    let span = info_span!("log_check", id = connection, peer = %peer);
                    let place = silent.enter(connection, key);
                    serving.push(async move {
                        let _held = slot;
                        if let Err(e) = self.serve(stream, place, standby).await {
                            warn!("a log check connection failed: {e:#}");
                        }
                    }.instrument(span));
                }
                Some(()) = serving.next(), if !serving.is_empty() => {}
            }
        }
    }

    /// Reads one operator's question and sends its answer. Any stranger can end a connection before its
    /// question, so those endings are logged quietly.
    /// Error cases:
    /// - the answer cannot be sent
    async fn serve(&self, mut stream: TcpStream, place: SilentPlace, standby: &StandbyKeys) -> anyhow::Result<()> {
        let asked = tokio::select! {
            asked = timeout(QUESTION_TIMEOUT, receive::<Ask>(&mut stream)) => Some(asked),
            () = place.evicted() => None,
        };
        match asked.filter(|_| place.leave()) {
            Some(Ok(Ok(ask))) => return self.respond(&mut stream, &ask, standby).await,
            Some(Ok(Err(e))) => debug!("the connection sent no question: {e:#}"),
            Some(Err(_)) => debug!("no question in time"),
            None => debug!("a newer connection took this silent one's place"),
        }
        Ok(())
    }

    /// Sends this member's answer to `ask`, read from `stream`, signed with `standby`: here, or by the member
    /// link, which answers on the same endpoint when the liveness rule runs (`liveness::link`).
    /// Error cases:
    /// - the answer cannot be sent
    pub(crate) async fn respond(&self, stream: &mut TcpStream, ask: &Ask, standby: &StandbyKeys) -> anyhow::Result<()> {
        let answer = self.answer(ask, standby).await;
        match &answer {
            Answer::Verified { .. } => {
                info!(seq = ask.statement.head.seq, turn = ask.statement.turn, "verified the log for the operator")
            }
            Answer::Refused { reason } => warn!(seq = ask.statement.head.seq, "refused a log check: {reason}"),
        }
        send(stream, &answer).await
    }

    /// This member's answer to `ask`: its quote over the statement and its `standby` key, with that key's
    /// hybrid signature over the same, once the question is signed by the checkpoint's signer and its replica
    /// verified that checkpoint in that turn assignment, at that turn's boundary; otherwise why not.
    pub(crate) async fn answer(&self, ask: &Ask, standby: &StandbyKeys) -> Answer {
        let answered = async {
            let (bound, evidence) = self.attest(ask, standby).await?;
            verified(standby, &bound, &self.config_sha256, evidence)
        };
        answered.await.unwrap_or_else(|e| Answer::Refused { reason: format!("{e:#}") })
    }

    /// The quote over `ask`'s statement and `standby`'s key, and the report data it binds, produced only once
    /// the question is authenticated, and once per challenge: a replay of the same question gets the evidence
    /// already produced.
    /// Error cases:
    /// - the challenge is not 32 bytes of hex, the replica has not verified that checkpoint or holds
    ///   another, the boundary is not the turn's, the question is not signed on both halves by the
    ///   checkpoint's signer under the ML-DSA-65 key the member holds for it, or none is held, the challenge
    ///   was answered for another question or standby key, `QUOTES_PER_MINUTE` were produced in the last
    ///   minute, or the quote cannot be produced
    async fn attest(&self, ask: &Ask, standby: &StandbyKeys) -> anyhow::Result<([u8; 64], Evidence)> {
        let nonce: [u8; 32] = hex::decode(&ask.nonce)
            .ok()
            .and_then(|nonce| nonce.try_into().ok())
            .context("the challenge is not 32 bytes")?;
        let checked = self.verifies(&ask.statement)?;
        let (signer, seq) = (checked.signer, ask.statement.head.seq);
        let pq = held_key(&self.operator_keys, signer).with_context(|| {
            format!("this member holds no ML-DSA-65 key checked for {signer}, which signed the checkpoint at seq {seq}")
        })?;
        let digest = ask_digest(self.domain, &nonce, &ask.statement);
        verify_hybrid(&Signer::hybrid(signer.0, pq), &digest.0, &ask.signature, ask.pq_signature.as_deref()).map_err(
            |e| {
                anyhow::anyhow!("the question is not signed by {signer}, which signed the checkpoint at seq {seq}: {e}")
            },
        )?;
        let key = (standby.address(), standby.pq_public_key().key_id());
        let bound = report_data(self.domain, &nonce, &ask.statement, &self.config_sha256, key);
        // Held across the quote, so replays sent in parallel wait for it and find its evidence.
        let mut quoted = self.quoted.lock().await;
        if let Some((asked, answered_by, evidence)) = quoted.by_nonce.get(&nonce) {
            anyhow::ensure!(
                (*asked, *answered_by) == (digest, key.0),
                "this challenge was answered for another question or standby key"
            );
            return Ok((bound, evidence.clone()));
        }
        quoted.admit(Instant::now())?;
        let quoting =
            Quoting { provider: self.provider, processor: self.processor.as_deref(), kds_base: &self.kds_base };
        let evidence =
            evidence::produce_with(&quoting, self.attestor.as_ref(), &self.platform, bound, Some(&self.collateral))
                .await?;
        quoted.remember(nonce, (digest, key.0), evidence.clone());
        Ok((bound, evidence))
    }

    /// The checkpoint this member's replica verified for `statement`, in its turn assignment, having applied every
    /// command of the statement's range.
    /// Error cases:
    /// - the boundary is not the turn's, the replica has not reached the seq or no longer retains
    ///   it, or holds another link, root or taken assignment there
    /// - the replica went on from a daily snapshot after the range's first command, so it applied none before it
    fn verifies(&self, statement: &Statement) -> anyhow::Result<Checked> {
        let head = statement.head;
        anyhow::ensure!(
            engine_core::turns::boundary(statement.turn) == Some(statement.boundary),
            "turn {}'s boundary is not {}",
            statement.turn,
            statement.boundary
        );
        let checked = self.checked.at(head.seq).with_context(|| match self.checked.latest() {
            Some(latest) if latest < head.seq => {
                format!("this replica has verified checkpoints through seq {latest}, not yet seq {}", head.seq)
            }
            _ => format!("this replica retains no checkpoint at seq {}", head.seq),
        })?;
        anyhow::ensure!(
            checked.head == head,
            "this replica verified another log at seq {}: link {} root {}",
            head.seq,
            checked.head.link,
            checked.head.root
        );
        anyhow::ensure!(
            checked.taken == Some((statement.turn, statement.position)),
            "this replica's log had taken {:?} at seq {}, not turn {} at position {}",
            checked.taken,
            head.seq,
            statement.turn,
            statement.position
        );
        anyhow::ensure!(
            checked.from <= statement.from,
            "this replica applied the log from seq {}, after seq {}, where the range it would vouch for starts",
            checked.from,
            statement.from
        );
        Ok(checked)
    }
}

/// The verification of the member running the config of `config_sha256` whose `evidence` binds `bound`, the
/// report data naming `standby`'s key, signed by that key, hybrid, beside the quote (`answer_digest`).
/// Error cases:
/// - AWS-LC fails to sign
pub(crate) fn verified(
    standby: &StandbyKeys,
    bound: &[u8; 64],
    config_sha256: &[u8; 32],
    evidence: Evidence,
) -> anyhow::Result<Answer> {
    let signed = standby.sign_hybrid(answer_digest(bound))?;
    let standby = StandbySignature {
        key: standby.address(),
        pq_public_key: standby.pq_public_key().to_base64(),
        signature: signed.ecdsa,
        pq_signature: signed.pq,
    };
    Ok(Answer::Verified { config_sha256: hex::encode(config_sha256), evidence, standby: Some(standby) })
}

#[cfg(test)]
pub(crate) mod tests;
