//! What a member's start reads before it connects for its turn's tail (#593): its sealed
//! certificate, the registry's rotation switch, the checkpoint setup at the vault's finalized checkpoint with its anchor checked
//! against the replica, the minter's emission schedule and the staking config's match with the staking contract, the
//! schedule's governance record, the posted log heads, the generation the turn's
//! keys are sealed in (a promotion's carried turn too), and a trusted time sample; the schedule's
//! reassignments its own log check reads are read beside them (`member/turn/open.rs`, `member/promoted.rs`).
//! The start after the confirmation reads none of
//! them again, so nothing between the handover and the member's first command reads the chain or
//! samples time; only the revalidation point sits between them.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Context;
use engine_core::emissions::EmissionSchedule;
use engine_core::types::{AccountId, Millis};
use tracing::{error, info};

use crate::checkpoints::ScheduledTurn;
use crate::checkpoints::setup::Setup;
use crate::config::NodeConfig;
use crate::custody::{ContractTerms, GovernanceRecord, RecordReader};
use crate::log::Checkpoint;
use crate::log_heads::StartupHeads;
use crate::metrics::Metrics;
use crate::node::KeyStart;
use crate::node::keys::{Keys, attestor_for};
use crate::node::member::Replica;
use crate::node::preflight::{emission_preflight, governance_preflight};
use crate::sequencer::replay::LiveReplay;
use crate::tee::attest_bundle;
use crate::tee::certificates::CertificateStore;
use crate::tee::clock::GuestClock;
use crate::tee::sealing::KeyStore;
use crate::tls::TlsIdentity;
use crate::trusted_time::Sample;

/// What a member read before it connected for its turn's tail.
pub(crate) struct Ready {
    /// The checkpoint setup at the vault's finalized checkpoint, with `[checkpoints]`.
    pub setup: Option<Setup>,
    /// The replica's checkpoint at the vault's finalized seq, which the vault authenticated.
    pub anchor: Option<Checkpoint>,
    /// The emission schedule the minter was deployed with: its period budget and start.
    pub minter_schedule: Option<EmissionSchedule>,
    /// The staking contract's immutable epoch and cooldown, with one configured: the final replica's
    /// staking config is checked against them before the member serves, with no read of the chain.
    pub staking_terms: Option<ContractTerms>,
    /// The schedule's governance record, with a vote or fault proof contract configured: the start records the
    /// config's contracts in the log only while it names no others.
    pub governance_record: Option<GovernanceRecord>,
    /// The posted log heads the start checks the copy against, with `[log_heads]`.
    pub heads: Option<StartupHeads>,
    /// The generation the turn's keys are sealed in, by turn, which its `TurnTaken` waits on.
    pub generations: BTreeMap<u64, u64>,
    /// A trusted time sample taken just before connecting, which admits the start's first stamps.
    pub sample: Sample,
    /// The sealed certificate, opened before connecting, with `[api.tls.acme]`: one that does not
    /// open refuses the turn before the incumbent stops.
    pub certificates: Option<Arc<CertificateStore>>,
    /// The promotion that made this member the operator, for a promoted start (#595): its
    /// checkpoints wait for the promotion's finality, and its reorg stops it.
    pub promoted: Option<crate::standby_key::chain::Promotion>,
    /// The schedule's reassignments the start's own log check reads (`log_check::read_reassigned`), set
    /// by the member's start, before it connects.
    pub reassigned: Option<crate::log_check::Reassigned>,
}

/// A member's start: its replica, the keys its tail handover sealed, what it read before
/// connecting, what the handover moved, and the venue feeds it opened ahead of its turn, if any.
pub(crate) struct Start {
    pub replica: Replica,
    pub store: KeyStore,
    pub ready: Ready,
    pub moved: Moved,
    pub feeds: Option<crate::node::price_feeds::Warm>,
}

/// What a tail handover moved: the bytes of the entries past the command at `after`, and how many of
/// them the copy took, the rest repeating entries it held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Moved {
    pub after: u64,
    pub entries: u64,
    pub bytes: u64,
}

impl Ready {
    /// Opens the sealed certificate the start serves, as a start under `start`'s flags does, then
    /// reads what the start needs from the chain for `signer`, the vault's signer whose key the
    /// handover brings, with `key`, the ML-DSA key the member holds for it, against `replica`, for `turn`'s keys sealed in `generation`, its member's
    /// registered hostname the one the certificate names, then takes the
    /// trusted time sample `sample` gives, last, so it is fresh when the start stamps under it.
    /// Error cases:
    /// - the sealed certificate does not open (see `keys::certificates`)
    /// - with a staking contract configured, the replica's or the genesis's staking config cannot be
    ///   checked against it or differs (see `staking_preflight`)
    /// - with a vote or fault proof contract configured, the schedule's governance record cannot be read or
    ///   names another (see `governance_preflight`), and with a sub-account factory configured, the chain's
    ///   differs or cannot be read (see `sub_account_preflight`)
    /// - the registry's rotation switch is off, or names another API hostname (see `check_rotation`)
    /// - the checkpoint setup fails, the replica does not retain the vault's finalized checkpoint, or
    ///   the vault does not authenticate it (see `Poster::startup`)
    /// - the minter's emission schedule cannot be read or differs from the log's (see `emission_preflight`)
    /// - the posted log heads cannot be read, or no trusted time sample can be taken
    pub(crate) async fn read(
        cfg: &NodeConfig,
        start: &KeyStart,
        metrics: &Metrics,
        (signer, key): (AccountId, Option<&engine_wire::PqPublicKey>),
        replica: &LiveReplay,
        (turn, generation): (&ScheduledTurn, u64),
        sample: impl Future<Output = anyhow::Result<Sample>>,
    ) -> anyhow::Result<Self> {
        let certificates = crate::node::keys::certificates(cfg, start)?;
        // Read here, before the member connects, so the start after the confirmation reads no more.
        let staking_terms = crate::node::preflight::read_terms(
            crate::custody::StakingTerms::connect(&cfg.custody)?.as_ref(),
            replica.engine().staking().map(|staking| &staking.config),
            cfg.genesis.staking.as_ref(),
        )
        .await?;
        crate::node::preflight::sub_account_preflight(cfg).await?;
        let governance_record = governance_preflight(RecordReader::connect(&cfg.custody)?.as_ref()).await?;
        crate::node::handover::check_rotation_for(cfg, &mut false, Some(turn.candidate)).await?;
        let setup = crate::checkpoints::setup::connect_successor(cfg, signer, metrics).await?;
        let anchor = match setup.as_ref().and_then(|setup| setup.posted_seq) {
            Some(seq) => Some(replica.checkpoint_at(seq).cloned().with_context(|| {
                format!("the replica does not retain the vault's finalized checkpoint at seq {seq}")
            })?),
            None => None,
        };
        let minter_schedule = match &setup {
            Some(setup) => {
                setup.poster.startup(anchor.as_ref()).await.context("checking the vault's anchor")?;
                Some(emission_preflight(cfg, replica.engine().emissions()).await?)
            }
            None => None,
        };
        let heads = crate::log_heads::setup::read_heads(cfg, (signer, key)).await?;
        let generations = BTreeMap::from([(turn.turn, generation)]);
        let sample = sample.await.context("taking the trusted time sample the start stamps under")?;
        Ok(Self {
            setup,
            anchor,
            minter_schedule,
            staking_terms,
            governance_record,
            heads,
            generations,
            sample,
            certificates,
            promoted: None,
            reassigned: None,
        })
    }

    /// What a promoted member's start reads (#595), as `read` does for a handover, but at the vault's
    /// latest block, which names `signer`, the promoted standby key, whose ML-DSA-65 key is `key`, before the
    /// promotion is final:
    /// the checkpoint setup's parent is the vault's latest accepted checkpoint, which the promotion
    /// fixed and the replica holds, and `candidate`'s registered hostname is the one the certificate
    /// names.
    /// Error cases:
    /// - as `read`, the replica's or the genesis's staking config included, or the latest view does not
    ///   name `signer`, or its checkpoint is neither the one the promotion fixed nor a later one `signer`
    ///   signed
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn read_promoted(
        cfg: &NodeConfig,
        start: &KeyStart,
        metrics: &Metrics,
        (signer, key): (AccountId, &engine_wire::PqPublicKey),
        candidate: AccountId,
        replica: &LiveReplay,
        promotion: crate::standby_key::chain::Promotion,
        sample: impl Future<Output = anyhow::Result<Sample>>,
    ) -> anyhow::Result<Self> {
        let certificates = crate::node::keys::certificates(cfg, start)?;
        let staking_terms = crate::node::preflight::read_terms(
            crate::custody::StakingTerms::connect(&cfg.custody)?.as_ref(),
            replica.engine().staking().map(|staking| &staking.config),
            cfg.genesis.staking.as_ref(),
        )
        .await?;
        crate::node::preflight::sub_account_preflight(cfg).await?;
        let governance_record = governance_preflight(RecordReader::connect(&cfg.custody)?.as_ref()).await?;
        crate::node::handover::check_rotation_for(cfg, &mut false, Some(candidate)).await?;
        let mut setup = crate::checkpoints::setup::connect_promoted(cfg, signer, metrics).await?;
        // This member's admin key is the operator's from the promotion's block, which the log's scan
        // has yet to reach: a benchmark hold only the outgoing key could end lifts, so the mirror
        // that hands the log over to this key comes in.
        let operator = cfg.operator()?;
        let (admin_key, admin_pq_key_id) = (operator.address, operator.pq_key_id);
        let since = Millis::try_from(promotion.at).unwrap_or(Millis::MAX).saturating_mul(1000);
        if let Some(setup) = setup.as_mut() {
            setup.registry_operator = Some(crate::checkpoints::RegistryOperator { admin_key, admin_pq_key_id, since });
        }
        let fixed = (promotion.checkpoint_seq > 0).then_some(promotion.checkpoint_seq);
        // The vault's latest is the checkpoint the promotion fixed, or, on a restart, a later one this
        // key posted: the vault takes checkpoints from its signer only.
        let latest = setup.as_ref().map_or(fixed, |setup| setup.posted_seq);
        anyhow::ensure!(
            latest >= fixed
                && (latest == fixed
                    || replica
                        .checkpoint_at(latest.unwrap_or(0))
                        .is_some_and(|checkpoint| { checkpoint.signer.parse::<AccountId>().ok() == Some(signer) })),
            "the vault's latest checkpoint is neither the one the promotion fixed at seq {} nor one this key signed",
            promotion.checkpoint_seq
        );
        let anchor = match latest {
            Some(seq) => Some(replica.checkpoint_at(seq).cloned().with_context(|| {
                format!("the replica does not retain the checkpoint the promotion fixed at seq {seq}")
            })?),
            None => None,
        };
        let minter_schedule = match &setup {
            Some(setup) => {
                let fixed = (promotion.checkpoint_seq, promotion.checkpoint_root);
                setup.poster.startup_promoted(anchor.as_ref(), fixed).await.context("checking the vault's anchor")?;
                Some(emission_preflight(cfg, replica.engine().emissions()).await?)
            }
            None => None,
        };
        // The promotion installed the standby key pair: its epoch's heads check under the pair's ML-DSA-65 key.
        let heads = crate::log_heads::setup::read_heads(cfg, (signer, Some(key))).await?;
        // The turn in effect the generation is carried into too, so the first command there is its `TurnTaken`.
        let generations = promotion.generations();
        let sample = sample.await.context("taking the trusted time sample the start stamps under")?;
        Ok(Self {
            setup,
            anchor,
            minter_schedule,
            staking_terms,
            governance_record,
            heads,
            generations,
            sample,
            certificates,
            promoted: Some(promotion),
            reassigned: None,
        })
    }
}

/// The keys a member's tail handover sealed in `store`, attested: the start opens no other store and
/// reads nothing.
/// Error cases:
/// - with real attestation, the guest kernel does not time on the TSC (alert
///   `clocksource_unprotected`), the keys do not parse, or the attestor cannot quote
pub(super) fn keys(cfg: &NodeConfig, store: KeyStore) -> anyhow::Result<Keys> {
    let attestor = attestor_for(cfg.tee.provider, &GuestClock::default())
        .inspect_err(|e| error!(alert = "clocksource_unprotected", "refusing to serve: {e:#}"))?;
    let held = store.keys();
    let (enclave, tls) = (held.enclave_key()?, TlsIdentity::new(held.tls_key()?)?);
    let bundle = enclave.attestation_bundle(cfg.file_sha256, tls.public_key_sha256);
    let attestation = Arc::new(attest_bundle(attestor.as_ref(), &bundle).context("attesting the enclave")?);
    info!(enclave = %enclave.address_hex(), generation = store.generation(), "the keys the tail handover sealed, attested");
    Ok(Keys { enclave: Arc::new(enclave), tls, store: Some(Arc::new(store)), attestor, attestation })
}

#[cfg(test)]
mod tests;
