//! Wires the liveness rule (#595) into an operator's node: with rotation on, `[log_heads]` and EVM
//! custody, the sequencer admits commands through the rule's gate, closed until its first read, the
//! poster posts v2 heads where the rule lets it, the API signs nothing while the fence stops the
//! enclave and carries the signed heads on every signed stream connection, and the operator vouches
//! for candidates' standby keys.

use std::sync::Arc;

use alloy::primitives::{Address, B256};
use anyhow::Context;
use engine_core::types::AccountId;
use futures_util::future::BoxFuture;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tracing::{info, warn};

use crate::api::Signing;
use crate::config::{CustodyProvider, NodeConfig, default_liveness_read_interval};
use crate::custody::StandbyReader;
use crate::liveness::link::Tcp;
use crate::liveness::operator::{Operator, PeerChecks, Signing as Signable};
use crate::liveness::{Gate, Released};
use crate::log_heads::SignedHead;
use crate::log_heads::setup::{Liveness, Setup};
use crate::log_heads::v2::HeldKeys;
use crate::node::member::promoted::watch::{Watched, watch};
use crate::node::shutdown::TaskResult;
use crate::sequencer::Request;
use crate::standby_key::chain::StandbyDomain;
use crate::standby_key::vouch::Service;
use crate::tee::sealing::KeyStore;
use crate::trusted_time::TrustedClock;

/// What the operator's rule needs, and what it shares with the API.
pub(super) struct Wiring {
    gate: Gate,
    signing: watch::Sender<Signable>,
    signed: watch::Receiver<Option<SignedHead>>,
    vault_signer: watch::Sender<Option<crate::liveness::VaultSigner>>,
}

/// What the API keeps of the rule: its gate, the signed heads, the vault's signer, and where the poster may
/// sign, which bounds the head v2 answers name.
pub(super) struct Shared {
    gate: Gate,
    signed: watch::Receiver<Option<SignedHead>>,
    vault_signer: watch::Receiver<Option<crate::liveness::VaultSigner>>,
    signing: watch::Receiver<Signable>,
}

impl Wiring {
    /// What the API keeps.
    pub(super) fn shares(&self) -> Shared {
        let (gate, signed, vault_signer) = (self.gate.clone(), self.signed.clone(), self.vault_signer.subscribe());
        Shared { gate, signed, vault_signer, signing: self.signing.subscribe() }
    }
}

/// Whether the rule runs on this node: with `[log_heads]` and EVM custody, whatever
/// `operator.rotation_enabled` says, since the chain can turn rotation on while the node runs and the
/// rule reads whether a turn names the operator itself.
pub(super) fn applies(cfg: &NodeConfig) -> bool {
    cfg.log_heads.is_some() && cfg.custody.provider == CustodyProvider::Evm
}

/// Closes the gate `setup` hands the sequencer, until the rule's first read, and gives the poster its
/// v2 heartbeat's inputs, for keys sealed in `store`, whose generation each head reads afresh.
pub(super) fn prepare(cfg: &NodeConfig, setup: Option<&mut Setup>, store: Option<&Arc<KeyStore>>) -> Option<Wiring> {
    let setup = setup.filter(|_| applies(cfg))?;
    let gate = Gate::closed();
    setup.gate = gate.clone();
    let (signing, signing_rx) = watch::channel(Signable::default());
    let (signed_tx, signed) = watch::channel(None);
    let keys = store.cloned().map(|store| {
        let read: HeldKeys = Arc::new(move || (B256::from(store.release().id()), store.generation()));
        read
    });
    setup.liveness = Some(Liveness { keys, signing: signing_rx, signed: signed_tx });
    Some(Wiring { gate, signing, signed, vault_signer: watch::channel(None).0 })
}

/// What the API and the node's supervision keep of the rule: what `start` shares, and the vouching
/// for candidates' standby keys, which a node with sealed keys and the rule's chain access answers.
pub(super) struct Serving {
    shared: Option<Shared>,
    vouching: Option<Arc<Service<StandbyReader>>>,
}

impl Serving {
    /// `signing`, stopped while the rule fences and carrying its signed heads, vouching as it can.
    pub(super) fn signing(self, signing: Signing) -> Signing {
        let signing = signing.with_vouching(self.vouching);
        match self.shared {
            Some(shared) => {
                signing.with_liveness(shared.gate, shared.signed, shared.vault_signer).with_rule(shared.signing)
            }
            None => signing,
        }
    }

    /// Whether the vault named another key than this enclave's, while the rule runs.
    pub(super) fn replacement(&self) -> Option<watch::Receiver<bool>> {
        self.shared.as_ref().map(|shared| shared.gate.replacement())
    }
}

/// How the operator's node started: by the promotion that made `key` the vault's signer, if one, and
/// the first seq it sequences, with keys sealed in `store`.
pub(super) struct Started<'a> {
    pub promoted: Option<crate::standby_key::chain::Promotion>,
    pub from_seq: u64,
    pub key: &'a Arc<crate::tee::EnclaveKey>,
    pub store: Option<&'a KeyStore>,
    /// The start's key choices, which a promoted operator's replacement standby key seals under.
    pub keys: &'a crate::node::KeyStart,
    /// The standby keys the rule verified in the process's earlier turns, which it keeps.
    pub kept: &'a Arc<crate::liveness::operator::Kept>,
}

/// Starts the operator's rule, with `wiring` from `prepare` and the sequencer's `released` heads, a
/// promoted member's promotion watch, and a candidate's standby key renewal; returns what the API and
/// the node's supervision keep of it.
/// Error cases:
/// - a custody quorum or the replacement key's attestor cannot be built
pub(super) fn start(
    cfg: &NodeConfig,
    (wiring, released): (Option<Wiring>, Option<watch::Receiver<Released>>),
    started: Started<'_>,
    sequencer: &mpsc::Sender<Request>,
    trusted: TrustedClock,
    tasks: &mut JoinSet<TaskResult>,
) -> anyhow::Result<Serving> {
    let vouching = vouching(cfg, started.store, started.key, trusted.clone())?;
    let (Some(wiring), Some(released)) = (wiring, released) else { return Ok(Serving { shared: None, vouching }) };
    let shared = wiring.shares();
    let key = AccountId(started.key.address());
    if let Some(promotion) = started.promoted {
        watch_promotion(cfg, &wiring, promotion, key, started.from_seq, tasks)?;
    }
    // A serving candidate keeps a promotable standby key for its release: a promotion consumed the
    // last one, and a release move, as an upgrade by `--predecessor` makes, voids it.
    if crate::node::member::standby::applies(cfg) {
        let renewal = crate::node::member::standby::renewal::Renewal::new(cfg, started.keys, vouching.clone())?;
        let trusted = trusted.clone();
        tasks.spawn(async move { ("standby renewal", renewal.run(trusted).await) });
    }
    let floor = started.promoted.map_or(0, |promotion| promotion.block);
    let platform = started.store.map(|store| (cfg.tee.provider, cfg.tee.cpu_models.clone(), store.platform()));
    spawn(cfg, wiring, (key, floor, platform, started.kept.clone()), released, sequencer, trusted, tasks)?;
    Ok(Serving { shared: Some(shared), vouching })
}

/// Spawns the checkpoint poster `setup` names, if any (see `checkpoints`), and returns its strike latch, which the API's
/// limits read (`limits::StrikeFreeze`), one never set without a poster.
pub(super) fn spawn_checkpoints(
    tasks: &mut JoinSet<TaskResult>,
    setup: Option<crate::checkpoints::setup::Setup>,
    sequencer: &mpsc::Sender<Request>,
    recovery: Vec<crate::checkpoints::Work>,
    final_signer: Option<AccountId>,
) -> crate::limits::StrikeFreeze {
    let Some(setup) = setup else { return Default::default() };
    let struck = setup.poster.struck.clone();
    tasks.spawn(checkpoints(setup, sequencer.clone(), recovery, final_signer));
    struck
}

/// The checkpoint poster's task: a promoted member's, whose signer `final_signer` names, waits for
/// the promotion's finality before it posts, so its checkpoints and payouts do too, reading strikes meanwhile.
async fn checkpoints(
    setup: crate::checkpoints::setup::Setup,
    sequencer: mpsc::Sender<Request>,
    recovery: Vec<crate::checkpoints::Work>,
    final_signer: Option<AccountId>,
) -> TaskResult {
    let strikes = match final_signer {
        Some(signer) => setup.poster.await_final_watching_strikes(signer).await,
        None => Default::default(),
    };
    let run = setup.poster.run_after_strikes(setup.rx, sequencer, recovery, setup.approvals, setup.times, strikes);
    ("checkpoints", run.await)
}

/// The watch over the release a node's keys are sealed in (`keys::watch_release`): a promoted node's,
/// whose signer `promoted` names, starts once its promotion is final, since the finalised schedule
/// names the outgoing holding until then, which the watch would page as a supersession.
/// Error cases:
/// - none; it runs until the node stops
pub(super) async fn watch_release(
    vault: impl crate::checkpoints::CheckpointChain,
    (store, promoted): (Arc<crate::tee::sealing::KeyStore>, Option<AccountId>),
    every: std::time::Duration,
    trusted: crate::trusted_time::TrustedClock,
    assignments: Option<Arc<dyn crate::handover::assigned::Assignments>>,
) -> anyhow::Result<()> {
    if let Some(signer) = promoted {
        crate::checkpoints::setup::await_signer_final(&vault, signer, every).await;
    }
    super::keys::watch_release(vault, store, every, trusted, assignments).await
}

/// Spawns the operator's rule for the enclave at `key` on `platform`, reading the sequencer's `released`
/// heads, and no block below `floor`, the one a promoted start read its promotion at.
/// Error cases:
/// - the custody quorum cannot be built
fn spawn(
    cfg: &NodeConfig,
    wiring: Wiring,
    (key, floor, platform, kept): (AccountId, u64, Option<PeerChecks>, Arc<crate::liveness::operator::Kept>),
    released: watch::Receiver<Released>,
    sequencer: &mpsc::Sender<Request>,
    trusted: TrustedClock,
    tasks: &mut JoinSet<TaskResult>,
) -> anyhow::Result<()> {
    let log_heads = cfg.log_heads.as_ref().context("the liveness rule reads [log_heads]")?.contract;
    let chain = StandbyReader::connect_named(&cfg.custody, log_heads, "liveness")?;
    let (chain_id, vault) = (cfg.custody.chain_id, Address::from(cfg.custody.vault.parse::<AccountId>()?.0));
    let (tick, sequencer, admin) = (cfg.node.tick, sequencer.downgrade(), cfg.operator()?.address);
    let read_every = cfg.liveness.as_ref().map_or_else(default_liveness_read_interval, |l| l.read_interval);
    tasks.spawn(async move {
        let operator = Operator {
            chain,
            asking: Tcp,
            chain_id,
            vault,
            log_heads,
            key,
            admin,
            gate: wiring.gate,
            trusted,
            released,
            signing: wiring.signing,
            tick,
            sequencer,
            vault_signer: wiring.vault_signer,
            poll: crate::liveness::operator::POLL,
            read_every,
            floor,
            platform,
            kept,
        };
        ("liveness", operator.run().await)
    });
    Ok(())
}

/// The operator's vouching for standby keys with the enclave key, for a node with sealed keys and the
/// rule's chain access.
/// Error cases:
/// - the custody quorum cannot be built
fn vouching(
    cfg: &NodeConfig,
    store: Option<&KeyStore>,
    key: &Arc<crate::tee::EnclaveKey>,
    trusted: TrustedClock,
) -> anyhow::Result<Option<Arc<Service<StandbyReader>>>> {
    let (Some(store), Some(log_heads)) = (store, cfg.log_heads.as_ref()) else { return Ok(None) };
    if cfg.custody.provider != CustodyProvider::Evm {
        return Ok(None);
    }
    let chain = StandbyReader::connect_named(&cfg.custody, log_heads.contract, "vouching")?;
    let vault = Address::from(cfg.custody.vault.parse::<AccountId>()?.0);
    let platform = (cfg.tee.provider, cfg.tee.cpu_models.clone(), store.platform());
    let service = Service::new(platform, trusted, chain, (cfg.custody.chain_id, vault), key.clone());
    Ok(Some(Arc::new(service)))
}

/// Spawns the watch over the promotion that made this enclave's key the vault's signer
/// (`member::promoted::watch`). The next start after it stops leaves the history sequenced from
/// `from_seq` untouched until a final block settles the promotion: it resumes the same promotion, and
/// quarantines a removed one (`member::promoted`).
/// Error cases:
/// - the custody quorum cannot be built
fn watch_promotion(
    cfg: &NodeConfig,
    wiring: &Wiring,
    promotion: crate::standby_key::chain::Promotion,
    key: AccountId,
    from_seq: u64,
    tasks: &mut JoinSet<TaskResult>,
) -> anyhow::Result<()> {
    let log_heads = cfg.log_heads.as_ref().context("the liveness rule reads [log_heads]")?.contract;
    let chain = StandbyReader::connect_named(&cfg.custody, log_heads, "promotion")?;
    let (chain_id, address) = (cfg.custody.chain_id, Address::from(cfg.custody.vault.parse::<AccountId>()?.0));
    let gate = wiring.gate.clone();
    let sealing = cfg.tee.sealing.as_ref().map(|sealing| sealing.dir.clone());
    tasks.spawn(async move {
        let outcome = async {
            let domain: BoxFuture<'_, anyhow::Result<StandbyDomain>> =
                Box::pin(StandbyDomain::read(&chain, chain_id, address));
            let domain = domain.await?;
            let watching = Watched { domain, key, promotion, from_seq };
            let watch: BoxFuture<'_, anyhow::Result<()>> =
                Box::pin(watch(&chain, &watching, &gate, sealing.as_deref()));
            watch.await
        };
        ("promotion", outcome.await)
    });
    Ok(())
}

/// Deletes the sealed copy of the keys a confirmed handover gave away (#595): matching prefixes show a
/// log complete, not that one enclave alone holds its keys, so a predecessor keeps no copy a host could
/// reopen beside its successor. A failure is logged; the generation it held is the successor's either
/// way.
pub(crate) fn forget(cfg: &NodeConfig, store: Option<&KeyStore>) {
    let (Some(store), Some(sealing)) = (store, cfg.tee.sealing.as_ref()) else { return };
    let path = crate::tee::sealing::file_for(&sealing.dir, &store.release(), store.generation());
    let removed = std::fs::remove_file(&path)
        .or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
        .and_then(|()| std::fs::File::open(&sealing.dir)?.sync_all());
    match removed {
        Ok(()) => info!(generation = store.generation(), "deleted the sealed keys the handover gave away"),
        Err(e) => warn!(path = %path.display(), "deleting the sealed keys the handover gave away failed: {e}"),
    }
}

#[cfg(test)]
mod tests;
