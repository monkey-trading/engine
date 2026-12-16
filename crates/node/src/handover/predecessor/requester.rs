//! The holder's check that a successor is the enclave its operator answers for. Every check of the
//! successor's release reads public values, which an enclave running that release on another host
//! satisfies as well, so every request must carry a hybrid signature over its report data by the successor's
//! standby key (`member_digest`), which only its own enclave holds, under the ML-DSA-65 key the request's
//! quote binds with it (`signatures::standby_report_data`), and the holder takes that key only
//! when the schedule lists it as the turn's member's promotable standby key, or, while the schedule lists
//! none, when an admission names it, signed by the key that answers for the successor
//! (`handover::admission`): the turn's admin key, the admin key of the operator the registry names while
//! rotation is on, or the operator key this release's log records while rotation is off. Nothing admits
//! a successor by its release alone.

use anyhow::{Context, ensure};
use engine_core::auth::Operator;
use engine_core::eip712::B256;
use engine_core::types::AccountId;
use engine_wire::{Signer, verify_hybrid};
use tracing::info;

use crate::checkpoints::CheckpointChain;
use crate::handover::quorum::Held;
use crate::handover::{Predecessor, Request, member_digest};
use crate::log::CheckpointDomain;
use crate::tee::sealing::Release;

/// Who answers for a successor: whose it is, for what is logged and refused, the key whose admission
/// admits it, with its ML-DSA-65 key's id where the registry names one beside the address or the log records one,
/// and the promotable standby key the schedule lists for it, if any.
pub(super) struct Answers {
    pub who: String,
    pub admin_key: AccountId,
    pub pq_key_id: Option<B256>,
    pub standby: Option<AccountId>,
}

impl<C: CheckpointChain> Predecessor<C> {
    /// Who answers for a successor that the vault's own release names, with no turn naming the operator,
    /// from `held`, what the custody quorum read at the checkpoint endpoint's block: while rotation is on,
    /// the operator the registry names, once it names `release`; while it is off, this release's log's
    /// operator key.
    /// Error cases:
    /// - rotation is on and the registry names no operator, or one running another release
    /// - rotation is off and the log's operator key cannot be read (`log_operator`)
    pub(super) async fn release_answers(&self, held: &Held, release: &Release) -> anyhow::Result<Answers> {
        if held.rotation {
            let named = held.named.context("rotation is on, but the vault names no registry")?;
            ensure!(
                named.release == release.id(),
                "the registry names release 0x{} for its operator, not the successor's 0x{}",
                hex::encode(named.release),
                hex::encode(release.id())
            );
            let who = "the registry's operator".to_owned();
            let pq_key_id = self.admission_pq_key_id(named.admin_key, named.admin_pq_key_id).await?;
            return Ok(Answers { who, admin_key: named.admin_key, pq_key_id, standby: None });
        }
        let Operator { address: admin_key, pq_key_id, .. } = self.log_operator().await?;
        Ok(Answers { who: "this log's operator".to_owned(), admin_key, pq_key_id, standby: None })
    }

    /// The ML-DSA-65 key id an admission by `admin_key`, which the registry pairs with `registered`, must carry: the
    /// registry's id, read where the address is, or with none the one the log records when `admin_key` is the log's
    /// operator address, so that an admin key's ECDSA half alone admits nothing.
    /// Error cases:
    /// - the registry names no id and the log's operator cannot be read (see `log_operator`)
    pub(super) async fn admission_pq_key_id(
        &self,
        admin_key: AccountId,
        registered: B256,
    ) -> anyhow::Result<Option<B256>> {
        match registered {
            B256::ZERO => self.recorded_pq_key_id(admin_key).await,
            id => Ok(Some(id)),
        }
    }

    /// The ML-DSA-65 key id an admission by `admin_key` must carry: the one the log records when `admin_key` is the
    /// log's operator address, so that the operator's ECDSA half alone admits nothing.
    /// Error cases:
    /// - the log's operator cannot be read (see `log_operator`)
    pub(super) async fn recorded_pq_key_id(&self, admin_key: AccountId) -> anyhow::Result<Option<B256>> {
        let operator = self.log_operator().await?;
        Ok(operator.pq_key_id.filter(|_| operator.address == admin_key))
    }

    /// The operator this release's log records, with its ML-DSA-65 key's id once recorded: from the sequencer while
    /// it runs, and once it has stopped from the one retained at the stop (`retain_operator`).
    /// Error cases:
    /// - the log records no operator key, or the sequencer is gone and none was retained
    async fn log_operator(&self) -> anyhow::Result<Operator> {
        match self.query(|engine| engine.operator().copied()).await {
            Ok(Some(key)) => Ok(key),
            Ok(None) => anyhow::bail!("this release's log records no operator key to admit a successor by"),
            Err(e) => self.retained_operator.lock().expect("the retained operator lock").ok_or(e),
        }
    }

    /// Retains the log's operator key as sequencing stops, which answers for a successor once the
    /// sequencer is gone; a read that fails leaves what was retained before, none in a node, which
    /// refuses such a successor.
    pub(super) async fn retain_operator(&self) {
        if let Ok(key) = self.query(|engine| engine.operator().copied()).await {
            *self.retained_operator.lock().expect("the retained operator lock") = key;
        }
    }
}

/// Refuses `request` unless the standby key that signed its `report_data` (`member_digest`), on both halves under
/// the ML-DSA-65 key the report data binds with it, is the promotable standby key `answers` names, or, with
/// none, an admission signed by `answers.admin_key`, and with its ML-DSA-65 key `answers.pq_key_id` when that names
/// one, names that key and its ML-DSA-65 key's id for `release`: the
/// key is sealed in the successor's own enclave, so an enclave running `release` on another host signs with
/// another key, which neither the schedule nor the operator answers for. A listed key alone answers while it is
/// listed, so an earlier admission of another stops counting once the candidate registers one.
/// Error cases:
/// - the request carries no hybrid standby signature, or one whose halves are not the key's it names
/// - the schedule lists another promotable key, or lists none and no admission names the key, its ML-DSA-65 key
///   and `release`, or the admission's signer is not `answers.admin_key`, or it lacks the ML-DSA-65 half
///   `answers.pq_key_id` names
pub(super) fn ensure_requester(
    domain: CheckpointDomain,
    answers: Answers,
    (request, report_data): (&Request, &[u8; 64]),
    release: &Release,
) -> anyhow::Result<()> {
    let Answers { who, admin_key, pq_key_id: admin_pq_key_id, standby } = answers;
    let signed = request.standby.as_ref().with_context(|| {
        format!("the request carries no hybrid signature by a standby key, which {who} must answer for")
    })?;
    let (key, pq) = (signed.key, signed.pq_key()?);
    let pq_key_id = pq.key_id();
    let digest = member_digest(domain, report_data);
    verify_hybrid(&Signer::hybrid(key.0, pq), &digest, &signed.signature, Some(&signed.pq_signature))
        .map_err(|e| anyhow::anyhow!("the request's standby signature is not standby key {key}'s: {e}"))?;
    if let Some(promotable) = standby {
        ensure!(
            key == promotable,
            "the request is signed by standby key {key}, but {who}'s promotable standby key is {promotable}, \
             which alone answers for it while the schedule lists it"
        );
        info!(%key, "{who}'s promotable standby key signed the request");
        return Ok(());
    }
    let admission = request.admission.as_ref().with_context(|| {
        format!(
            "the request is signed by standby key {key}, and the schedule lists no promotable standby key for {who}, \
             and no admission names it"
        )
    })?;
    ensure!(
        admission.names((key, pq_key_id), release.id()),
        "the admission names standby key {} with ML-DSA-65 key {:?} for release {}, not the request's {key} with \
         0x{} for 0x{}",
        admission.key,
        admission.pq_key_id,
        admission.release,
        hex::encode(pq_key_id),
        hex::encode(release.id())
    );
    admission
        .check_signed_by(domain, (admin_key, admin_pq_key_id))
        .with_context(|| format!("the admission naming standby key {key} is not signed by {who}"))?;
    info!(%key, %admin_key, "{who}'s key admitted the standby key that signed the request");
    Ok(())
}
