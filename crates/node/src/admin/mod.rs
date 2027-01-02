//! `engine admin`: signs an admin command with the operator's keys and submits it to a node's
//! `POST /v1/admin`, over TLS pinned to the node's attested key, or delivers secrets into its enclave
//! (`secrets`). The ECDSA half signs on a Ledger, or, as a development option, from a key file or the
//! `OPERATOR_KEY` environment variable, never the command line, where other users of the machine could read it;
//! an operator whose ML-DSA-65 key the config names signs with it too, from its passphrase-encrypted file
//! (`pq_file`). No key leaves this process: the node holds only the operator's public keys.
//!
//! A market spec file holds the keys of a `[[genesis.markets]]` entry, and a parameters file those of
//! `[genesis.params]`, at its top level with no table header.

mod action;
pub use action::AdminAction;
mod admission;
mod benchmark_feed;
mod benchmark_watch;
mod binary_vol;
mod call;
pub(crate) use call::{NodeApi, call, recorded_identity, submit};
mod command;
mod input;
mod keys;
pub(crate) mod ledger;
mod nonce;
mod option_surface;
mod pq_file;
mod registration;
pub use pq_file::Passphrase;
#[cfg(test)]
pub(crate) use registration::registration_typed_hashes;
mod signer;
use input::signing_operator;
pub(crate) use nonce::retry_nonce_conflict;
pub(crate) use signer::AdminSigner;
#[cfg(test)]
pub(crate) use signer::PqKey;
mod secrets;
mod staking;
mod take_over;
mod tls;
/// The pinned TLS connection, for the wrapped-requests dev scenario's inspecting proxy.
#[cfg(test)]
pub(crate) use tls::connect as connect_pinned;
mod worker_routing;
use worker_routing::worker_routing;

pub use input::{HexKey, KeyEnv};

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::Args;
use engine_core::auth::{MAX_EXPIRY_AHEAD_MS, Operator};
use engine_core::command::{AdminCommand, AdminRequest};
use engine_core::types::Millis;
use hyper::{Method, Uri};

use crate::clock::now_ms;
use crate::config::NodeConfig;
use crate::telemetry::{Telemetry, init_telemetry};

/// How long one call to the node may take, connection included.
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// How far ahead a signed command expires: half the engine's bound, so it is accepted with this
/// machine's clock up to two and a half minutes off the node's either way.
const EXPIRES_IN_MS: Millis = MAX_EXPIRY_AHEAD_MS / 2;
/// How long the publisher worker waits on stopping for its alerts to reach their webhooks.
const ALERT_DRAIN_GRACE: Duration = Duration::from_secs(10);

#[derive(Args)]
pub struct AdminArgs {
    /// The node's config, which names the operator's public key and the custody chain and vault
    /// that admin commands are signed for.
    #[arg(short, long, env = "CONFIG_PATH", default_value = "config/dev.toml")]
    config: PathBuf,
    /// The node's API, as `https://host:port`.
    #[arg(short, long, default_value = "https://127.0.0.1:8080")]
    node: Uri,
    /// The node's attested TLS key hash, in hex: `/v1/attestation`'s `tls_public_key_sha256`, once its bundle is
    /// checked against the quote. The connection is refused for any other key. Required by every command but
    /// `deliver-secrets` and `secrets-status`, which check a quote instead and do not use the API, and `sign-admission`.
    #[arg(short, long, value_parser = tls::parse_pin)]
    pin: Option<[u8; 32]>,
    /// A file holding the operator's private key in hex. Without it, `OPERATOR_KEY_FILE` names the
    /// file, or `OPERATOR_KEY` holds the key.
    #[arg(short, long)]
    key_file: Option<PathBuf>,
    /// The key is the one an operator rotation handed over to, not the config's `operator.public_key` and
    /// `operator.pq_public_key`.
    #[arg(long)]
    rotated: bool,
    #[command(flatten)]
    keys: keys::KeyArgs,
    #[command(subcommand)]
    action: AdminAction,
}

/// Runs what the command line asks for: a secrets delivery or status read, or an admin command.
/// Error cases:
/// - see `secrets::deliver`, `secrets::status`, `admission::sign`, `registration::sign`, and `run`
pub async fn dispatch(args: AdminArgs, env: KeyEnv) -> anyhow::Result<()> {
    match &args.action {
        AdminAction::DeliverSecrets(deliver) => {
            let cfg = NodeConfig::load(&args.config)?;
            crate::init_logging(&cfg.logging.level)?;
            let (signer, _) = args.signer(&cfg, env).await?;
            secrets::deliver(&cfg, &signer, deliver).await
        }
        AdminAction::SecretsStatus(peer) => {
            let cfg = NodeConfig::load(&args.config)?;
            crate::init_logging(&cfg.logging.level)?;
            secrets::status(&cfg, peer).await
        }
        AdminAction::SignAdmission(admission) => {
            let cfg = NodeConfig::load(&args.config)?;
            admission::sign(&cfg, &args.keys.signer_as_itself(args.key_file.as_deref(), env).await?, admission).await
        }
        AdminAction::SignRegistration(registration) => {
            let cfg = NodeConfig::load(&args.config)?;
            let signer = args.keys.signer_as_itself(args.key_file.as_deref(), env).await?;
            registration::sign(&cfg, &signer, registration).await
        }
        AdminAction::SignTakeOver(take_over) => {
            let cfg = NodeConfig::load(&args.config)?;
            let signer = args.keys.signer_as_itself(args.key_file.as_deref(), env).await?;
            take_over::sign(&cfg, &signer, take_over).await
        }
        AdminAction::PqKeygen { out } => pq_file::keygen(out, args.keys.passphrase_file(&env).as_deref()),
        _ => run(args, env).await.map(drop),
    }
}

impl AdminArgs {
    /// The operator's signer, held to the config's operator, or with `--rotated` to its own pair (see
    /// `signing_operator`), and the operator it signs as.
    /// Error cases:
    /// - see `KeyArgs::signer` and `signing_operator`
    async fn signer(&self, cfg: &NodeConfig, env: KeyEnv) -> anyhow::Result<(AdminSigner, Operator)> {
        let configured = cfg.operator()?;
        let signer = self.keys.signer(&configured, self.key_file.as_deref(), self.rotated, env).await?;
        let operator = signing_operator(configured, &signer, self.rotated, &self.config)?;
        Ok((signer, operator))
    }
}

/// Signs the command with the operator's next nonce and submits it, printing the signed request and
/// the events the engine produced. Returns the request it sent.
/// Error cases:
/// - the config does not load, or the key is missing, unreadable, malformed, or not the config's
///   operator key
/// - `--pin` is missing
/// - a spec or parameters file cannot be read, does not parse, or fails validation
/// - the node cannot be reached in time, or refuses the request (see `call`)
/// - a staking config whose epoch or cooldown is not the staking contract's, a staking contract the
///   registry did not deploy, or one that cannot be read (see `staking::check`)
/// - a rotation naming an ML-DSA-65 key id while the log records none for the operator
/// - the engine rejects the command
/// - for the publisher worker, its alert routes or outbox cannot start, or stop
pub async fn run(args: AdminArgs, env: KeyEnv) -> anyhow::Result<AdminRequest> {
    let cfg = NodeConfig::load(&args.config)?;
    let worker = match args.action {
        AdminAction::SyncBenchmarks { .. } => Some("benchmark-worker"),
        AdminAction::SyncBinaryVol { .. } => Some("binary-vol-worker"),
        _ => None,
    };
    let Some(worker) = worker else {
        crate::init_logging(&cfg.logging.level)?;
        return run_configured(args, env, now_ms, cfg).await;
    };
    // A worker is a process of its own, so its alerts need routing of their own, and an outbox beside
    // the node's rather than the node's.
    let Telemetry { alerts, .. } = init_telemetry(&cfg, |var| std::env::var(var).ok())?;
    let mut routing = worker_routing(alerts, &cfg, worker).await?;
    let outcome = tokio::select! {
        result = run_configured(args, env, now_ms, cfg) => result,
        stopped = routing.stopped() => Err(stopped),
    };
    routing.drain(ALERT_DRAIN_GRACE).await;
    outcome
}

/// `run`, with expiries counted from `clock`.
/// Error cases:
/// - see `run`
#[cfg(test)]
pub(crate) async fn run_with_clock(
    args: AdminArgs,
    env: KeyEnv,
    clock: impl Fn() -> Millis,
) -> anyhow::Result<AdminRequest> {
    let cfg = NodeConfig::load(&args.config)?;
    run_configured(args, env, clock, cfg).await
}

/// Runs one configured operator client with its explicit clock.
/// Error cases:
/// - see `run`
async fn run_configured(
    args: AdminArgs,
    env: KeyEnv,
    clock: impl Fn() -> Millis,
    cfg: NodeConfig,
) -> anyhow::Result<AdminRequest> {
    let (signer, operator) = args.signer(&cfg, env).await?;
    // A rotation names the key whose possession it proved, from one read of its file.
    let rotation = match &args.action {
        AdminAction::RotateOperator { address, new_pq_key_file, new_pq_passphrase_file } => {
            let new_pq = new_pq_key_file.as_deref();
            let pq_key_id =
                new_pq.map(|file| pq_file::prove_possession(file, new_pq_passphrase_file.as_deref())).transpose()?;
            cfg.refuse_rotation_to_test_key(*address, pq_key_id)?;
            Some(AdminCommand::RotateOperator { address: *address, pq_key_id })
        }
        _ => None,
    };
    let node = NodeApi { url: args.node, pin: args.pin.context("--pin is required for this command")? };
    if let AdminAction::SyncBenchmarks { watch } = args.action {
        return benchmark_feed::run(&cfg, &node, &signer, &operator, clock, watch).await;
    }
    if let AdminAction::SyncBinaryVol { watch } = args.action {
        return binary_vol::run(&cfg, &node, &signer, &operator, clock, watch).await;
    }
    let secrets_file = match &args.action {
        AdminAction::InitStaking { secrets_file, .. } => secrets_file.clone(),
        _ => None,
    };
    let command = match rotation {
        Some(rotation) => rotation,
        None => args.action.command()?,
    };
    if let AdminCommand::InitStaking(staking) = &command {
        staking::check(cfg, secrets_file.as_deref(), staking).await?;
    }
    let path = format!("/v1/accounts/{}/nonce", operator.address);
    let input::NonceView { next_nonce } = call(&node, Method::GET, &path, None).await?;
    let identity = recorded_identity(&node, &operator).await?;
    // As the node refuses it: the release before would read the rotation without the id, signed by no key.
    if matches!(command, AdminCommand::RotateOperator { pq_key_id: Some(_), .. }) && identity.pq_key_id.is_none() {
        bail!(
            "the log records no ML-DSA-65 key id for the operator yet, so a rotation names an address alone: leave out \
             --new-pq-key-file"
        );
    }
    let req = signer.sign_admin(&identity, command, next_nonce, clock() + EXPIRES_IN_MS).await?;
    println!("{}", serde_json::to_string(&req)?);
    let events = submit(&node, &req).await?;
    println!("{}", serde_json::to_string(&events)?);
    // The withdrawals the queue pays after the command follow its outcome.
    if let Some(reason) = crate::sequencer::genesis::rejection(&events) {
        bail!("the engine rejected the command: {reason}");
    }
    Ok(req)
}

/// `command` signed by `key` for `operator`'s domain, with `nonce`, to expire at `expires_at`, and for an operator
/// naming an ML-DSA-65 key id, by the ML-DSA-65 key whose seed is `key`'s scalar too, as the tests' operators sign.
#[cfg(test)]
pub(crate) fn sign(
    key: &k256::ecdsa::SigningKey,
    operator: &engine_core::auth::Operator,
    command: AdminCommand,
    nonce: u64,
    expires_at: Millis,
) -> AdminRequest {
    let domain = engine_core::eip712::domain(operator.chain_id, operator.vault);
    let hash = engine_core::eip712::admin_hash(&domain, &command, nonce, expires_at);
    let pq = operator.pq_key_id.map(|_| PqKey::twin(key).sign(hash).expect("AWS-LC signs"));
    let signature = engine_core::eip712::sign(key, &hash);
    AdminRequest { command, auth: engine_core::auth::RequestAuth { nonce, expires_at, signature, pq } }
}

#[cfg(test)]
mod tests;
