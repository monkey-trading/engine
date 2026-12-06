//! The operator's side of the log check: once its sequencer publishes a check due, at a boundary it holds
//! on through or at a checkpoint within its turn that covers a waiting approval, its node asks the
//! members of the turn's order, first position first, for an attested verification of the checkpoint,
//! signing each question with its enclave key, skipping its own candidate, each member that sequenced the
//! covered range under any release, each release that did, each member the schedule promoted or skipped
//! to in a turn the range spans, and each member with no handover endpoint, and gives the first it admits
//! to the sequencer. Each question is hybrid, and each answer carries, beside its quote, the member's standby
//! key's hybrid signature, which must be the member's promotable standby key where the schedule lists one, as
//! the custody quorum reads it at the round's finalized block, and is otherwise the key the quote binds. A
//! round that no member answers is tried again for the same checkpoint; a check that stays due pages
//! `log_check_pending`, and each check the sequencer takes ends the wait.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use engine_core::eip712::B256;
use engine_core::turns::TURN_MS;
use engine_core::types::AccountId;
use engine_verify::CpuModel;
use engine_wire::{Signer, verify_hybrid};
use ring::rand::{SecureRandom, SystemRandom};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, timeout};
use tracing::{Instrument, info, info_span, warn};

use crate::checkpoints::{CheckpointChain, HandoverSource, Observation, View};
use crate::config::TeeProvider;
use crate::handover::evidence;
use crate::handover::quorum::ReleaseQuorum;
use crate::handover::{MESSAGE_TIMEOUT, receive, same_policy, send};
use crate::log::CheckpointDomain;
use crate::log_check::{Answer, Ask, Due, Sequencers, Statement, answer_digest, ask_digest, report_data};
use crate::sequencer::Request;
use crate::tee::EnclaveKey;
use crate::tee::sealing::{Platform, Release};
use crate::trusted_time::TrustedClock;

/// How long one member gets to answer, its quote's collateral fetch included.
const ASK_TIMEOUT: Duration = if cfg!(test) { Duration::from_secs(5) } else { Duration::from_secs(90) };
/// How long after a round no member answered the node asks again.
const RETRY: Duration = if cfg!(test) { Duration::from_millis(200) } else { Duration::from_secs(60) };
/// How long a check may stay due before it pages: withdrawals approved since the last verified head
/// wait for it. Thirty minutes, or half a turn when that is shorter, since the next turn's check
/// restarts the count, as each verified check does.
const PENDING_ALERT_AFTER: Duration = if cfg!(test) {
    Duration::from_millis(600)
} else if TURN_MS / 2 < 30 * 60_000 {
    Duration::from_millis(TURN_MS.unsigned_abs() / 2)
} else {
    Duration::from_secs(30 * 60)
};

/// The operator node's asking for the checks its sequencer publishes as due.
pub(crate) struct Asker<C> {
    vault: C,
    /// The custody quorum, which reads each member's promotable standby key at the vault's finalized block.
    quorum: Arc<dyn ReleaseQuorum>,
    sequencer: mpsc::WeakSender<Request>,
    due: watch::Receiver<Option<Due>>,
    domain: CheckpointDomain,
    provider: TeeProvider,
    /// The CPU models a verifier's quote may come from, each at its own minimum TCB.
    cpu_models: Vec<CpuModel>,
    /// This enclave's platform, whose guest policy a verifier's must be.
    platform: Platform,
    /// The enclave key that signs this node's checkpoints, and so its questions.
    key: Arc<EnclaveKey>,
    trusted: TrustedClock,
}

impl<C: CheckpointChain> Asker<C> {
    /// Asks for each check `due` publishes, through `vault`'s finalized schedule, signing each question
    /// with `key`, and gives what it admits to `sequencer`, verifying quotes as `provider` does at
    /// `trusted` time and each answer's standby key against what `quorum` reads at the same block.
    pub(crate) fn new(
        (vault, quorum): (C, Arc<dyn ReleaseQuorum>),
        sequencer: &mpsc::Sender<Request>,
        due: watch::Receiver<Option<Due>>,
        (domain, provider, cpu_models, platform): (CheckpointDomain, TeeProvider, Vec<CpuModel>, Platform),
        key: Arc<EnclaveKey>,
        trusted: TrustedClock,
    ) -> Self {
        let sequencer = sequencer.downgrade();
        Self { vault, quorum, sequencer, due, domain, provider, cpu_models, platform, key, trusted }
    }

    /// Asks for each check due until the sequencer stops.
    /// Error cases:
    /// - none: a round no member answers is tried again
    pub(crate) async fn run(mut self) -> anyhow::Result<()> {
        // The turn of the checks due since the instant, unverified, and whether they paged.
        let mut pending: Option<(u64, Instant, bool)> = None;
        loop {
            let due = self.due.borrow_and_update().clone();
            let Some(due) = due else {
                if let Some((turn, _, true)) = pending.take() {
                    info!(alert_resolved = "log_check_pending", turn, "no log check is due");
                }
                if self.due.changed().await.is_err() {
                    return Ok(());
                }
                continue;
            };
            if pending.is_none_or(|(turn, ..)| turn != due.turn) {
                if let Some((turn, _, true)) = pending {
                    info!(alert_resolved = "log_check_pending", turn, "another turn's check is due now");
                }
                pending = Some((due.turn, Instant::now(), false));
            }
            let span = info_span!("log_check", turn = due.turn, seq = due.head.seq);
            let (turn, since, alerted) = pending.as_mut().expect("set above");
            // The page is due once the check has waited `PENDING_ALERT_AFTER`, however long a round runs.
            let outcome = {
                let round = self.check(&due).instrument(span.clone());
                tokio::pin!(round);
                loop {
                    if *alerted {
                        break round.as_mut().await;
                    }
                    tokio::select! {
                        biased;
                        () = tokio::time::sleep_until(*since + PENDING_ALERT_AFTER) => {
                            *alerted = true;
                            span.in_scope(|| {
                                warn!(
                                    alert = "log_check_pending",
                                    turn = *turn,
                                    "no member has verified the log through checkpoint {} for \
                                     {PENDING_ALERT_AFTER:?}: withdrawals approved since the last verified head \
                                     wait",
                                    due.head.seq
                                )
                            });
                        }
                        outcome = round.as_mut() => break outcome,
                    }
                }
            };
            match outcome {
                // The next check due, in this turn or another, waits from now.
                Ok(true) => {
                    if let Some((turn, _, true)) = pending.take() {
                        span.in_scope(|| {
                            info!(alert_resolved = "log_check_pending", turn, "a member verified the log")
                        });
                    }
                    continue;
                }
                Ok(false) => span.in_scope(|| info!("the sequencer no longer waits for this check")),
                Err(e) => span.in_scope(|| warn!("no member verified the log this round: {e:#}")),
            }
            tokio::select! {
                changed = self.due.changed() => if changed.is_err() { return Ok(()) },
                () = tokio::time::sleep(RETRY) => {}
            }
        }
    }

    /// Asks the qualifying members of `due`'s turn order, first to last, and gives the first
    /// verification it admits to the sequencer: whether the sequencer took it.
    /// Error cases:
    /// - the vault or the schedule cannot be read, or no member's verification is admitted
    async fn check(&self, due: &Due) -> anyhow::Result<bool> {
        let at = self.vault.observe(View::Finalized, &[]).await?;
        let signer_epoch = at.lifecycle.as_ref().map_or(1, |lifecycle| lifecycle.signer_epoch);
        let boundary = engine_core::turns::boundary(due.turn).context("the turn has no boundary")?;
        let statement = Statement {
            signer_epoch,
            boundary,
            turn: due.turn,
            position: due.position,
            set: due.set,
            head: due.head,
            from: due.from,
        };
        let order = self.vault.turn_order(&at, due.turn).await.context("reading the turn's order")?;
        let mut failures = Vec::new();
        // A member the schedule promoted or skipped to after the in-office assignment may have sequenced
        // part of the range before the log mirrored it: it is not asked.
        let since = due.excluded.in_office.0;
        let reassigned = due.excluded.reassigned(&self.vault.reassignments(since..due.turn.saturating_add(1)).await?);
        for member in qualifying(&order, due) {
            if reassigned.contains(&member.candidate) {
                failures.push(format!("{}: promoted or skipped to in a turn the range spans", member.candidate));
                continue;
            }
            let asked = timeout(ASK_TIMEOUT, self.ask(member, &statement, &due.excluded)).await;
            let verified = match asked.unwrap_or_else(|_| Err(anyhow!("no answer in {ASK_TIMEOUT:?}"))) {
                Ok((release, standby)) => {
                    self.ensure_promotable(&at, member.candidate, standby).await.map(|()| release)
                }
                Err(e) => Err(e),
            };
            match verified {
                Ok(release) => {
                    info!(verifier = %member.candidate, release = %release, "a member verified the log");
                    return self.give(due, member.candidate, release).await;
                }
                Err(e) => {
                    warn!(member = %member.candidate, endpoint = %member.handover_endpoint, "this member's check was not admitted: {e:#}");
                    failures.push(format!("{}: {e:#}", member.candidate));
                }
            }
        }
        bail!(
            "no qualifying member of turn {}'s order verified seq {}: [{}]",
            due.turn,
            due.head.seq,
            failures.join("; ")
        )
    }

    /// Asks `member` to verify `statement`: the release it proves and the standby key that signed the answer,
    /// once admitted (see `admit`).
    /// Error cases:
    /// - the question cannot be signed, the connection or the exchange fails, or the answer is not admitted
    async fn ask(
        &self,
        member: &HandoverSource,
        statement: &Statement,
        excluded: &Sequencers,
    ) -> anyhow::Result<(B256, AccountId)> {
        let mut nonce = [0u8; 32];
        SystemRandom::new().fill(&mut nonce).map_err(|_| anyhow!("the RNG failed"))?;
        let signed = self.key.sign_hybrid(ask_digest(self.domain, &nonce, statement).0)?;
        let mut stream = timeout(MESSAGE_TIMEOUT, TcpStream::connect(&member.handover_endpoint))
            .await
            .context("connecting timed out")?
            .context("connecting")?;
        let ask = Ask {
            nonce: hex::encode(nonce),
            statement: *statement,
            signature: signed.ecdsa,
            pq_signature: Some(signed.pq),
        };
        send(&mut stream, &ask).await?;
        let answer: Answer = receive(&mut stream).await?;
        let now = self.trusted.since_sample_ms().map(|ms| ms / 1000);
        let checks = Checks {
            domain: self.domain,
            provider: self.provider,
            cpu_models: &self.cpu_models,
            own: &self.platform,
            now_seconds: now,
        };
        admit(&checks, (&nonce, statement), member, excluded, answer)
    }

    /// Refuses `standby`, the key a member's answer is signed by, unless it is `candidate`'s promotable standby
    /// key wherever the schedule lists one, as the custody quorum reads it at `at`, the vault's finalized block
    /// the round read the turn's order at; with none listed, the key the answer's quote binds stands.
    /// Error cases:
    /// - the quorum cannot read the key at that block, or the schedule lists another one
    async fn ensure_promotable(
        &self,
        at: &Observation,
        candidate: AccountId,
        standby: AccountId,
    ) -> anyhow::Result<()> {
        let read = self.quorum.promotable(at, candidate).await;
        let listed = read.context("reading the member's promotable standby key through the custody quorum")?;
        if let Some(listed) = listed {
            anyhow::ensure!(
                standby == listed,
                "the answer is signed by standby key {standby}, not candidate {candidate}'s promotable standby key \
                 {listed}"
            );
        }
        Ok(())
    }

    /// Gives the verification by `candidate`'s member on `release` to the sequencer: whether it took it.
    /// Error cases:
    /// - the sequencer has stopped
    async fn give(&self, due: &Due, candidate: AccountId, release: B256) -> anyhow::Result<bool> {
        let sequencer = self.sequencer.upgrade().context("the sequencer has stopped")?;
        let (reply, taken) = oneshot::channel();
        sequencer
            .send(Request::LogChecked { head: due.head, candidate, release, reply })
            .await
            .ok()
            .context("the sequencer has stopped")?;
        let taken = taken.await.context("the sequencer has stopped")?;
        if !taken {
            info!(release = %release, "the sequencer refused a verification its node admitted: the check due changed during the round");
        }
        Ok(taken)
    }
}

/// What a verification is checked against: this deployment, this enclave's quote provider, the CPU
/// models it takes quotes from, and its platform, and trusted time in seconds, which a hardware
/// quote's chain is checked at.
pub(crate) struct Checks<'a> {
    pub domain: CheckpointDomain,
    pub provider: TeeProvider,
    pub cpu_models: &'a [CpuModel],
    pub own: &'a Platform,
    pub now_seconds: Option<i64>,
}

/// The members of `order` the node asks for `due`'s check, in order: not its own candidate, with a
/// handover endpoint, and neither the member nor its release having sequenced any of the covered range.
pub(crate) fn qualifying<'a>(order: &'a [HandoverSource], due: &'a Due) -> impl Iterator<Item = &'a HandoverSource> {
    order.iter().filter(|member| {
        member.candidate != due.candidate
            && !member.handover_endpoint.is_empty()
            && !due.excluded.include(member.candidate, B256::from(member.release))
    })
}

/// The release `member`'s `answer` to `nonce` and `statement` proves, and the standby key that signed it, when
/// it counts as the check: its quote binds them, the config hash it names and the standby key with its
/// ML-DSA-65 key's id, from a CPU model `checks` lists at that model's minimum TCB and under this enclave's
/// guest policy; that key signed the answer on both halves; and the measurement with that config is the release
/// `member`'s candidacy registered, neither of which sequenced any of the covered range (`excluded`).
/// Error cases:
/// - the member refused, or answered with no hybrid standby signature, as a member from before them does
/// - any of those checks fails
pub(crate) fn admit(
    checks: &Checks<'_>,
    (nonce, statement): (&[u8; 32], &Statement),
    member: &HandoverSource,
    excluded: &Sequencers,
    answer: Answer,
) -> anyhow::Result<(B256, AccountId)> {
    let (config_sha256, evidence, standby) = match answer {
        Answer::Verified { config_sha256, evidence, standby } => (config_sha256, evidence, standby),
        Answer::Refused { reason } => bail!("the member refused: {reason}"),
    };
    let standby = standby.context(
        "the answer carries no hybrid signature by the member's standby key, as a member from before hybrid member \
         messages answers",
    )?;
    let config_sha256: [u8; 32] = hex::decode(&config_sha256)
        .ok()
        .and_then(|config| config.try_into().ok())
        .context("the config hash is not 32 bytes of hex")?;
    let pq = standby.pq_key()?;
    let bound = report_data(checks.domain, nonce, statement, &config_sha256, (standby.key, pq.key_id()));
    let peer = evidence::verify(checks.provider, checks.cpu_models, &evidence, &bound, checks.now_seconds, None)?;
    same_policy(checks.own, &peer)?;
    let key = standby.key;
    verify_hybrid(&Signer::hybrid(key.0, pq), &answer_digest(&bound), &standby.signature, Some(&standby.pq_signature))
        .map_err(|e| anyhow!("the answer is not signed by the standby key {key} its quote binds: {e}"))?;
    let release = B256::from(Release { launch_digest: peer.launch_digest, config_sha256 }.id());
    anyhow::ensure!(
        release == B256::from(member.release),
        "the quote proves release {release}, not {}, which candidate {} registered",
        B256::from(member.release),
        member.candidate
    );
    anyhow::ensure!(
        !excluded.include(member.candidate, release),
        "candidate {} or its release {release} sequenced part of the range it would verify",
        member.candidate
    );
    Ok((release, key))
}

#[cfg(test)]
mod tests;
