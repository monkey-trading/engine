//! A member's standby side of the liveness rule (#595), beside its following: its standby keys,
//! sealed for its release (`standby_key`); the member link it answers on its registered handover
//! endpoint; its liveness caller, with `[liveness]`; the vouched registration of its standby key; and
//! the check, each stint, whether a promotion made that key the vault's signer.
//!
//! The schedule takes a registration only from the candidate's own account, which the node does not
//! hold: once a vouch arrives, the node writes the registration, with its `registerStandby` call, to
//! `standby-registration.json` in the sealing directory and raises `standby_unregistered` naming it,
//! for the candidate to send, until the schedule lists the key as promotable. The call carries the standby
//! key's ML-DSA-65 public key and stores its blob in the key store the vault's verifier reads, about 19.3M
//! gas for a key not stored yet.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::Address;
use anyhow::Context;
use engine_core::types::{AccountId, Millis};
use futures_util::future::BoxFuture;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::{info, warn};

use crate::clock::Clock;
use crate::config::NodeConfig;
use crate::custody::StandbyReader;
use crate::handover::evidence::{CollateralCache, Quoting};
use crate::liveness::caller::{Caller, Endpoint, Reached};
use crate::liveness::chain::{LivenessDomain, Member as SetMember, candidate_of, members, promotable};
use crate::liveness::link::{Copy, Server};
use crate::log_check::answer::Answering;
use crate::metrics::Metrics;
use crate::node::KeyStart;
use crate::node::member::standby::attestation::Attesting;
use crate::node::member::standby::registration::{REGISTRATION, remove_registration};
use crate::standby::Followed;
use crate::standby_key::chain::{Promotion, StandbyChain, StandbyDomain, StandbyState, standby_state};
use crate::standby_key::vouch::{Service, request};
use crate::standby_key::{StandbyKeys, StandbyStart};
use crate::tee::certificates::CertificateStore;
use crate::tee::{Attestor, SignerPair};
use crate::tls::TlsIdentity;
use crate::tls::acme::CertificateTask;
use crate::trusted_time::{Sample, TrustedClock};

/// How long before a written registration's vouch expires a new one is asked for.
const RENEW_BEFORE: Duration = Duration::from_secs(10 * 60);
/// How long a vouch request to the operator's API may take.
const VOUCH_TIMEOUT: Duration = Duration::from_secs(60);

/// A member's standby keys and what runs beside its following on them.
pub(crate) struct Standby {
    pub(in crate::node::member) keys: Arc<StandbyKeys>,
    candidate: AccountId,
    domain: StandbyDomain,
    chain: StandbyReader,
    copy: Copy,
    /// The member link and the liveness caller, each returning its name if it ever ends.
    tasks: JoinSet<&'static str>,
    /// The sealing directory, where the registration is written.
    dir: PathBuf,
    /// The written registration's vouch expiry, in Unix seconds, and its voucher's pair: its address and its
    /// ML-DSA-65 key's PQ key id.
    written: Option<(u64, SignerPair)>,
    /// Whether the `standby_unregistered` episode is open, and whether `standby_key_excluded` has paged.
    unregistered: bool,
    excluded: bool,
    /// The standby key's attestation the member link serves, quoted afresh by a task beside it.
    attesting: Arc<tokio::sync::Mutex<Attesting>>,
    /// The member's trusted time samples, which the member link's vouches check expiries against.
    samples: watch::Sender<Option<Sample>>,
    /// The member's answers to the operator's log checks, which the member link gives on the endpoint.
    answering: Option<Arc<Answering>>,
    /// The standby key's certificate store, with `[api.tls.acme]` (`certificate`), and the node's
    /// metrics, which its certificate's gauges report in.
    certificates: Option<(Arc<CertificateStore>, Arc<Metrics>)>,
    /// A serving operator's own vouching with the vault's signer key (`renewal`): a set of no other
    /// member has no one else to ask.
    vouching: Option<Arc<Service<StandbyReader>>>,
    /// Held for each send from the liveness caller's account, shared with the process's fallback fixer.
    sends: Arc<crate::liveness::fallback::Sends>,
    /// The ML-DSA key the member holds for the vault's signer, which its liveness caller checks chain heads under.
    operator_keys: crate::standby::HeldKeys,
    /// The process's clock, which the member link and the standby certificate read.
    clock: Arc<dyn Clock>,
}

/// Whether a member runs the rule's standby side: rotation on, `[log_heads]`, EVM custody, sealing.
pub(crate) fn applies(cfg: &NodeConfig) -> bool {
    cfg.operator.rotation_enabled
        && cfg.log_heads.is_some()
        && cfg.custody.provider == crate::config::CustodyProvider::Evm
        && cfg.tee.sealing.is_some()
}

/// Whether the rule's standby side applies and `cfg`'s admin key belongs to a registered candidate at
/// the latest agreed block: only a candidate has a standby key to prepare before rotation turns on, and
/// any other node's rotation check decides at once. `false` when the chain cannot be read, which the
/// rotation check then reads for itself.
pub(crate) async fn prepares(cfg: &NodeConfig) -> bool {
    if !applies(cfg) {
        return false;
    }
    let read = async {
        let log_heads = cfg.log_heads.as_ref().context("[log_heads]")?.contract;
        let chain = StandbyReader::connect_named(&cfg.custody, log_heads, "candidate")?;
        let vault = Address::from(cfg.custody.vault.parse::<AccountId>()?.0);
        let domain = StandbyDomain::read(&chain, cfg.custody.chain_id, vault).await?;
        let block = chain.latest().await?;
        candidate_of(&block, &domain, cfg.operator()?.address).await
    };
    let read: BoxFuture<'_, anyhow::Result<Option<AccountId>>> = Box::pin(read);
    read.await
        .inspect_err(|e| warn!("reading whether this node's admin key is a candidate's failed: {e:#}"))
        .is_ok_and(|candidate| candidate.is_some())
}

/// Every key the vault names at the latest agreed block from signer epoch `from` on, while the rule
/// applies: a promotion names its key there before finality does (#595), and a later one may name
/// another before the first is final, so a rebuilt copy replays under each, as the live one did.
/// None while the rule does not apply, since no promotion names a key then.
/// Error cases:
/// - the custody quorum cannot be built or read
pub(crate) async fn named_since(cfg: &NodeConfig, from: u64) -> anyhow::Result<Vec<AccountId>> {
    if !applies(cfg) {
        return Ok(Vec::new());
    }
    named_at_latest(cfg, from).await
}

/// Every key the vault names at the latest agreed block from signer epoch `from` on, up to `UNFINAL_EPOCHS` epochs
/// past it (`signers_from`), read through the custody quorum `[log_heads]` sits beside.
/// Error cases:
/// - there is no `[log_heads]`, or the custody quorum cannot be built or read
pub(crate) async fn named_at_latest(cfg: &NodeConfig, from: u64) -> anyhow::Result<Vec<AccountId>> {
    let log_heads = cfg.log_heads.as_ref().context("[log_heads]")?.contract;
    let chain = StandbyReader::connect_named(&cfg.custody, log_heads, "signers")?;
    let vault = Address::from(cfg.custody.vault.parse::<AccountId>()?.0);
    let read: BoxFuture<'_, anyhow::Result<Vec<AccountId>>> = Box::pin(async {
        let block = chain.latest().await?;
        crate::standby_key::chain::signers_from(&block, vault, from).await
    });
    read.await
}

impl Standby {
    /// Opens or generates this release's standby keys for the candidate whose admin key `cfg` names,
    /// serves their attestation, the one kept beside the seal while current, else one quoted at `reached`
    /// (`Attesting::open`), its collateral through `collateral`, and starts the member link, with the task that
    /// quotes it afresh, with `[liveness]` the liveness caller, and with `[api.tls.acme]` the standby
    /// certificate beside the following, all reading the time from `clock`.
    /// With them it returns the promotion that made the key the vault's signer, if its reseal waits.
    /// Error cases:
    /// - the chain cannot be read, the admin key belongs to no candidate, or the keys cannot be opened
    ///   or sealed
    pub(crate) async fn open(
        cfg: &NodeConfig,
        start: &KeyStart,
        answering: Option<Arc<Answering>>,
        metrics: Arc<Metrics>,
        (sends, operator_keys): (Arc<crate::liveness::fallback::Sends>, crate::standby::HeldKeys),
        (clock, collateral, reached): (Arc<dyn Clock>, Arc<CollateralCache>, Option<Millis>),
    ) -> anyhow::Result<(Self, Option<Promotion>)> {
        let log_heads = cfg.log_heads.as_ref().context("[log_heads]")?.contract;
        let sealing = cfg.tee.sealing.as_ref().context("a member seals its keys")?;
        let chain = StandbyReader::connect(&cfg.custody, log_heads)?;
        let vault = Address::from(cfg.custody.vault.parse::<AccountId>()?.0);
        let domain = StandbyDomain::read(&chain, cfg.custody.chain_id, vault).await?;
        let admin = cfg.operator()?.address;
        let read: BoxFuture<'_, anyhow::Result<Option<AccountId>>> = Box::pin(async {
            let block = chain.latest().await?;
            candidate_of(&block, &domain, admin).await
        });
        let candidate = read.await?.with_context(|| format!("admin key {admin} belongs to no registered candidate"))?;
        let sealer = crate::node::keys::sealer(cfg.tee.provider, start)?;
        let opened = StandbyKeys::open_or_generate(&sealing.dir, sealer, cfg.file_sha256, &chain, &domain, candidate);
        let (keys, promotion) = match opened.await? {
            StandbyStart::Standby { keys, generated } => {
                info!(key = %keys.address(), %candidate, generated, "the member's standby key is open");
                // A registration written for the key this one replaced is no longer to be sent.
                if generated {
                    remove_registration(&sealing.dir)?;
                }
                (keys, None)
            }
            StandbyStart::Promoted { keys, promotion } => (keys, Some(promotion)),
        };
        let (keys, copy) = (Arc::new(keys), Copy::default());
        let attestor = crate::node::keys::attestor_for(cfg.tee.provider, &crate::tee::clock::GuestClock::default())?;
        let tee = (cfg.tee.provider, cfg.tee.processor.clone(), cfg.tee.kds_base.clone());
        let quote = attestation::quote((keys.clone(), candidate, domain), tee, Arc::from(attestor), collateral);
        let checks = (cfg.tee.provider, cfg.tee.cpu_models.clone());
        let mut attesting = Attesting::new(quote, (&keys, candidate, domain), checks, &sealing.dir, Some(copy.clone()));
        // Before the member link answers; a promoted start serves none, as it starts as the operator.
        if let Some(reached) = reached.filter(|_| promotion.is_none()) {
            attesting.open(reached).await;
        }
        let mut standby = Self {
            keys,
            candidate,
            domain,
            chain,
            copy,
            tasks: JoinSet::new(),
            dir: sealing.dir.clone(),
            written: None,
            unregistered: false,
            excluded: false,
            attesting: Arc::new(tokio::sync::Mutex::new(attesting)),
            samples: watch::channel(None).0,
            answering,
            certificates: certificate::store(cfg, start).map(|store| (store, metrics)),
            vouching: None,
            sends,
            operator_keys,
            clock,
        };
        let samples = standby.samples.subscribe();
        standby.spawn(cfg, samples)?;
        Ok((standby, promotion))
    }

    /// Starts the member link on the handover endpoint, with `[liveness]` the liveness caller, and with
    /// the standby certificate store its certificate on the API's listener.
    /// Error cases:
    /// - a custody quorum or the caller's endpoint cannot be built, or the standby TLS key does not load
    fn spawn(&mut self, cfg: &NodeConfig, samples: watch::Receiver<Option<Sample>>) -> anyhow::Result<()> {
        if let Some((certificates, metrics)) = &self.certificates {
            let identity = TlsIdentity::new(self.keys.tls_key()?)?;
            let trusted = TrustedClock::new(self.clock.clone(), samples.clone(), cfg.time.max_drift);
            let sealed = certificate::sealed(&self.keys, certificates, trusted);
            if let Some(task) = CertificateTask::configured(&cfg.api, identity.key, metrics, Some(sealed))? {
                let (listen, api) = (cfg.node.listen, cfg.api.clone());
                self.tasks.spawn(async move {
                    certificate::run(listen, identity.acceptors, api, task).await;
                    "standby certificate"
                });
            }
        }
        let (attesting, clock) = (self.attesting.clone(), self.clock.clone());
        let trusted = TrustedClock::new(clock, samples.clone(), cfg.time.max_drift);
        self.tasks.spawn(async move { match attestation::refreshing(attesting, trusted).await {} });
        let log_heads = cfg.log_heads.as_ref().context("[log_heads]")?;
        let vault = self.domain.vault;
        let handover = cfg.tee.sealing.as_ref().and_then(|sealing| sealing.handover.as_ref());
        if let Some(handover) = handover {
            let (clock, platform) = (self.clock.clone(), self.keys.platform());
            let server = Server {
                listen: handover.listen,
                deployment: (cfg.custody.chain_id, vault),
                member: self.candidate,
                copy: self.copy.clone(),
                standby: self.keys.clone(),
                provider: cfg.tee.provider,
                cpu_models: cfg.tee.cpu_models.clone(),
                platform,
                trusted: TrustedClock::new(clock, samples.clone(), cfg.time.max_drift),
                chain: StandbyReader::connect_named(&cfg.custody, log_heads.contract, "member_link")?,
                domain: self.domain,
                answering: self.answering.clone(),
            };
            self.tasks.spawn(async move { match server.run().await {} });
        }
        if let (Some(liveness), Some(checkpoints)) = (&cfg.liveness, &cfg.checkpoints) {
            let caller = Caller {
                chain: StandbyReader::connect_named(&cfg.custody, log_heads.contract, "liveness_caller")?,
                sending: Endpoint::new(checkpoints, liveness, cfg.custody.chain_id)?,
                domain: LivenessDomain { standby: self.domain, log_heads: log_heads.contract },
                copy: self.copy.clone(),
                min_balance: liveness.min_balance,
                poll: liveness.read_interval,
                clock: Arc::new(Reached(TrustedClock::new(self.clock.clone(), samples, cfg.time.max_drift))),
                sends: self.sends.clone(),
                keys: self.operator_keys.clone(),
            };
            self.tasks.spawn(async move {
                if let Err(e) = caller.run().await {
                    warn!("the liveness caller stopped: {e:#}");
                }
                "liveness caller"
            });
        } else {
            warn!("no [liveness] caller: this member witnesses, promotes and relays nothing for a failed operator");
        }
        Ok(())
    }

    /// Seals the operator key a follower of this member checked, `held`, with the standby keys once it changes, for a
    /// restart to hold again (`restore_held`); a write that fails warns, and the next turn of the loop tries again.
    pub(in crate::node::member) fn seal_held(&self, held: &crate::standby::HeldKeys) {
        let Some(checked) = crate::standby::operator_key::sealable(held) else { return };
        if let Err(e) = self.keys.seal_held_operator_key(checked) {
            warn!("sealing the operator key a follower of this member checked failed: {e:#}");
        }
    }

    /// Holds again in `held`, while it holds nothing, the operator key a follower of this member checked and the standby
    /// keys sealed before a restart, unless the vault's signer epoch at the latest block the custody quorum agrees on
    /// has moved past it but to the epoch this member's own promotion opened, whose signer is its standby key
    /// (`operator_key::restore`). Whether it did.
    /// Error cases:
    /// - the signer or the epoch cannot be read, or the sealed key does not decode
    pub(in crate::node::member) async fn restore_held(&self, held: &crate::standby::HeldKeys) -> anyhow::Result<bool> {
        let Some(sealed) = self.keys.held_operator_key() else { return Ok(false) };
        let (signer, epoch) = crate::standby::operator_key::signer_and_epoch(&self.chain, self.domain.vault).await?;
        crate::standby::operator_key::restore(held, &sealed, epoch, signer == self.address())
    }

    /// Holds in `held` the ML-DSA-65 key this member handed over with the signer's keys, `handed`, under the vault's
    /// signer and signer epoch at the latest block the custody quorum agrees on (`operator_key::seed`). Whether it did.
    /// Error cases:
    /// - the signer or the epoch cannot be read
    pub(in crate::node::member) async fn seed_handed(
        &self,
        held: &crate::standby::HeldKeys,
        handed: (AccountId, engine_wire::PqPublicKey),
    ) -> anyhow::Result<bool> {
        crate::standby::operator_key::seed_handed(&self.chain, self.domain.vault, held, handed).await
    }

    /// Restarts the member link and the liveness caller once either has ended or panicked, with
    /// `liveness_task_restarted`: the member never follows on without them.
    /// Error cases:
    /// - a custody quorum or the caller's endpoint cannot be built again
    pub(crate) async fn supervise(&mut self, cfg: &NodeConfig) -> anyhow::Result<()> {
        let mut ended = Vec::new();
        while let Some(joined) = self.tasks.try_join_next() {
            ended.push(joined.map_or_else(|e| format!("a task that panicked ({e})"), |name| format!("the {name}")));
        }
        if ended.is_empty() {
            // A restart that failed left nothing running: try it again.
            return match self.tasks.is_empty() {
                true => self.spawn(cfg, self.samples.subscribe()),
                false => Ok(()),
            };
        }
        warn!(
            alert = "liveness_task_restarted",
            "{} of this member stopped: restarting the member link and the liveness caller",
            ended.join(" and ")
        );
        self.tasks.shutdown().await;
        let samples = self.samples.subscribe();
        self.spawn(cfg, samples)
    }

    /// Takes the member's latest trusted time sample, for the vouches the member link answers.
    pub(crate) fn sampled(&self, sample: Sample) {
        self.samples.send_replace(Some(sample));
    }

    /// Stops the link and the caller, freeing the handover endpoint.
    pub(crate) async fn stop(mut self) {
        self.tasks.shutdown().await;
    }

    /// What the member link answers from, for the follower to record into.
    pub(crate) fn copy(&self) -> Copy {
        self.copy.clone()
    }

    /// The candidate the keys are for.
    pub(crate) fn candidate(&self) -> AccountId {
        self.candidate
    }

    /// The standby key's address.
    pub(crate) fn address(&self) -> AccountId {
        self.keys.address()
    }

    /// The promotion that made the standby key the vault's signer, while it is its turn's latest
    /// assignment, at the latest agreed block.
    /// Error cases:
    /// - the chain cannot be read
    pub(crate) async fn promotion(&self) -> anyhow::Result<Option<Promotion>> {
        let state: BoxFuture<'_, anyhow::Result<StandbyState>> =
            Box::pin(standby_state(&self.chain, &self.domain, self.candidate, self.keys.address()));
        Ok(match state.await? {
            StandbyState::Promoted(promotion) => Some(promotion),
            StandbyState::Promotable | StandbyState::Unregistered | StandbyState::Unusable(_) => None,
        })
    }

    /// The members of the set the turn in effect was drawn from, at the latest agreed block; none
    /// before a turn is drawn.
    /// Error cases:
    /// - the chain cannot be read
    pub(crate) async fn turn_members(&self) -> anyhow::Result<Vec<SetMember>> {
        let log_heads = Address::ZERO;
        let read: BoxFuture<'_, anyhow::Result<Vec<SetMember>>> = Box::pin(async move {
            let block = self.chain.latest().await?;
            let domain = LivenessDomain { standby: self.domain, log_heads };
            let set = crate::liveness::chain::turn_set(&block, &domain).await?;
            match set {
                Some(turn) => members(&block, &self.domain, turn).await,
                None => Ok(Vec::new()),
            }
        });
        read.await
    }

    /// Asks for a vouch and writes the registration, while the schedule does not list the key as
    /// promotable and no written registration's vouch is still good: from `operator`'s API first,
    /// then from each member of the turn in effect's set on its handover endpoint. Quotes the vouch's request
    /// with `attestor` at `reached`, trusted time's lower bound, serving it on the member link only while the
    /// link serves no attestation: the task beside the link quotes the one it serves (`attestation`).
    /// Error cases:
    /// - none: a failed read or vouch is retried at the next call
    pub(crate) async fn register(
        &mut self,
        quoting: &Quoting<'_>,
        attestor: &dyn Attestor,
        reached: Millis,
        operator: Option<&Followed>,
    ) {
        let read: BoxFuture<'_, anyhow::Result<Option<AccountId>>> = Box::pin(async {
            let block = self.chain.latest().await?;
            promotable(&block, &self.domain, self.candidate).await
        });
        match read.await {
            Ok(Some(key)) if key == self.keys.address() => {
                if std::mem::take(&mut self.unregistered) {
                    info!(
                        alert_resolved = "standby_unregistered",
                        "the schedule lists the standby key {key} as promotable"
                    );
                }
                // The operator takes this member's statuses on both halves of the key once it verifies the
                // key's attestation, which the member link answers with from the task beside it.
                return;
            }
            Ok(_) if self.excluded().await => return,
            Ok(_) => {}
            Err(e) => return warn!("reading whether the standby key is registered failed: {e:#}"),
        }
        let now = u64::try_from(reached / 1000).unwrap_or(0);
        if let Some((expiry, pair)) = self.written.filter(|(expiry, _)| *expiry > now + RENEW_BEFORE.as_secs()) {
            // Good until its renewal, while the schedule still takes its voucher's pair.
            match self.takes(pair).await {
                Ok(true) => return,
                Ok(false) => {
                    let voucher = pair.address;
                    info!(%voucher, expiry, "the written registration's voucher may no longer vouch: asking again")
                }
                Err(e) => return warn!("reading whether the written vouch's voucher may vouch failed: {e:#}"),
            }
        }
        let asked = request(quoting, attestor, &self.keys, &self.domain, self.candidate, reached).await;
        let request = match asked {
            Ok(request) => request,
            Err(e) => return warn!("quoting the standby key for a vouch failed: {e:#}"),
        };
        // The operator takes this member's statuses on it until the registration lands: on the task's
        // attestation, or on this one while the task serves none.
        if self.copy.attestation(self.keys.address()).is_err() {
            self.copy.attested(&request);
        }
        let Some(registration) = self.vouched(&request, operator).await else {
            return warn!(key = %self.keys.address(), "no operator or member vouched for the standby key: asking again later");
        };
        match self.write(&registration) {
            Ok(()) => {
                self.written = Some((request.expiry, registration.voucher));
                if !std::mem::replace(&mut self.unregistered, true) {
                    let (key, candidate, schedule, expiry) =
                        (self.keys.address(), self.candidate, self.domain.schedule, request.expiry);
                    warn!(
                        alert = "standby_unregistered",
                        "the standby key {key} is not registered: send the registerStandby call in {REGISTRATION} to the schedule {schedule} from the account of candidate {candidate} before the vouch expires at {expiry}, with the gas limit the chain estimates for it, about 21.2M of execution, 19.3M of it its ML-DSA-65 key's blob"
                    );
                }
            }
            Err(e) => warn!("writing the standby key's registration failed: {e:#}"),
        }
    }

    /// Stops the link and the caller, freeing the handover endpoint, and gives back the standby keys.
    /// Error cases:
    /// - a task still holds the keys
    pub(crate) async fn into_keys(mut self) -> anyhow::Result<StandbyKeys> {
        self.tasks.shutdown().await;
        // Its quote holds the keys too.
        drop(self.attesting);
        Arc::try_unwrap(self.keys).map_err(|_| anyhow::anyhow!("the standby keys are still in use"))
    }
}

pub(crate) mod attestation;
pub(crate) mod certificate;
mod excluded;
pub(in crate::node) mod handed;
mod keep;
pub(super) use keep::Kept;
pub(in crate::node::member) use keep::unauthenticated_tail;
mod orphans;
mod registration;
pub(crate) mod renewal;
mod vouching;
