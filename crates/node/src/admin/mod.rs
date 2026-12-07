//! `engine admin`: signs an admin command with the operator's keys and submits it to a node's
//! `POST /v1/admin`, over TLS pinned to the node's attested key, or delivers secrets into its enclave
//! (`secrets`). The ECDSA half signs on a Ledger, or, as a development option, from a key file or the
//! `OPERATOR_KEY` environment variable, never the command line, where other users of the machine could read it;
//! an operator whose ML-DSA-65 key the config names signs with it too, from its passphrase-encrypted file
//! (`pq_file`). No key leaves this process: the node holds only the operator's public keys.
//!
//! A market spec file holds the keys of a `[[genesis.markets]]` entry, and a parameters file those of
//! `[genesis.params]`, at its top level with no table header.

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
pub use pq_file::Passphrase;
mod signer;
use input::signing_operator;
pub(crate) use nonce::retry_nonce_conflict;
pub(crate) use signer::AdminSigner;
#[cfg(test)]
pub(crate) use signer::PqKey;
mod secrets;
mod staking;
mod tls;
mod worker_routing;
use worker_routing::worker_routing;

pub use input::{HexKey, KeyEnv};

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};
use chrono::{DateTime, Utc};
use clap::{ArgAction, Args, Subcommand};
use engine_core::auth::{MAX_EXPIRY_AHEAD_MS, Operator};
use engine_core::command::{AdminCommand, AdminRequest};
use engine_core::emissions::TokenUnits;
use engine_core::types::{AccountId, MarketId, Millis};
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

/// The admin commands the operator may send.
#[derive(Subcommand)]
pub enum AdminAction {
    /// Schedule a corporate action from TOML, before its previous-close cutoff.
    ScheduleCorporateAction { file: PathBuf },
    /// List a market, or replace a listed market's spec and calendar, from a TOML market spec.
    UpsertMarket { file: PathBuf },
    /// From V81, relist several markets at once, all or nothing, from TOML market specs, as an offset
    /// group's calendar changes: each passes `upsert-market`'s checks, the parameters' grid is checked
    /// over the result, and weekend scheduling and close-outs run once after all of them.
    RelistMarkets {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Replace the protocol parameters from a TOML file.
    SetParams { file: PathBuf },
    /// Set a benchmark rate, in bps a year. From protocol V46 it moves at most 300 bps a day from the
    /// applied rates next to its date.
    SetBenchmarkRate {
        benchmark: String,
        #[arg(allow_negative_numbers = true)]
        annual_bps: i64,
    },
    /// Fetch publisher histories and sequence their effective dates through the signed operator channel.
    SyncBenchmarks {
        /// Repeat at benchmarks.interval; run as a separate operator service.
        #[arg(long)]
        watch: bool,
    },
    /// From V107, keep binary options' volatility levels set from the source `[binary_vol]` names: each level the
    /// source reads, clamped to what a set may take now, signed with the operator key.
    SyncBinaryVol {
        /// Repeat at binary_vol.interval; run as a separate operator service.
        #[arg(long)]
        watch: bool,
    },
    /// Set the operator's stress floor for one market, or for every market without `--market`.
    /// A market's level never falls below what its automatic triggers set. From protocol V46 the
    /// floor is at most level 1 and lapses 72 hours after it is set, unless it is set again.
    SetStressFloor {
        level: usize,
        #[arg(short, long)]
        market: Option<MarketId>,
    },
    /// Stop (`true`) or allow (`false`) new risk in one market, or in every market without
    /// `--market`. Trades that reduce or close a position are always allowed.
    SetReduceOnly {
        #[arg(action = ArgAction::Set)]
        reduce_only: bool,
        #[arg(short, long)]
        market: Option<MarketId>,
    },
    /// Give notice of a new profit fee and/or close-out level (from V35), of new stress parameters (from V49), of new
    /// toxicity score tiers (from V54), of a new profit fee curve (from V55), and of a new volume tier table (from
    /// V59), and of a new portfolio grid (from V81): a `set-params` carrying them applies only from `--effective-at`,
    /// at least seven days after the notice is logged, and the fee, the level and each tier's score and add-on must
    /// each stay within 50% of their launch values, from V55 with the fee at or above its launch value and the curve at
    /// or above its launch curve at every hold, and from V59 with the volume tiers no more generous than at launch, and
    /// from V76 with the corporate bounds no looser than at launch. It replaces a pending notice, whatever that names.
    AnnounceParams {
        #[arg(long)]
        profit_fee_bps: Option<i64>,
        #[arg(long)]
        closeout_level_bps: Option<i64>,
        /// A TOML parameters file whose stress levels, move window and cooldown a later
        /// `set-params` applies, such as the file it will carry.
        #[arg(long)]
        stress_from: Option<PathBuf>,
        /// A TOML parameters file whose toxicity score tiers a later `set-params` applies.
        #[arg(long)]
        score_tiers_from: Option<PathBuf>,
        /// A TOML parameters file whose profit fee curve a later `set-params` applies.
        #[arg(long)]
        profit_fee_curve_from: Option<PathBuf>,
        /// A TOML parameters file whose volume tier table a later `set-params` applies.
        #[arg(long)]
        volume_tiers_from: Option<PathBuf>,
        /// From V76, a TOML parameters file whose rollover time a later `set-params` applies.
        #[arg(long)]
        rollover_from: Option<PathBuf>,
        /// From V76, a TOML parameters file whose corporate action bounds a later `set-params` applies.
        #[arg(long)]
        corporate_bounds_from: Option<PathBuf>,
        /// From V81, a TOML file holding `groups = [...]`, the offset grid a later `set-params` applies:
        /// the launch grid's groups, members and loadings, with each residual shock and floor share from
        /// its launch value up to its bound.
        #[arg(long)]
        portfolio_grid: Option<PathBuf>,
        #[command(flatten)]
        series: option_surface::SeriesNotices,
        /// When the new values may apply from, in RFC 3339 (`2027-01-01T00:00:00Z`).
        #[arg(long)]
        effective_at: DateTime<Utc>,
    },
    /// Give notice of a listed market's new financing markup, in bps a year (from V49): an
    /// `upsert-market` carrying it applies only from `--effective-at`, at least seven days after the
    /// notice is logged. It replaces that market's pending markup notice.
    AnnounceMarkup {
        market: MarketId,
        #[arg(allow_negative_numbers = true)]
        markup_bps: i64,
        /// When the new markup may apply from, in RFC 3339 (`2027-01-01T00:00:00Z`).
        #[arg(long)]
        effective_at: DateTime<Utc>,
    },
    /// Give notice of a listed market's new spread bands, margin bands and/or financing markup, in
    /// bps a year (from V52), weekend margin (from V60), price rules (from V76), minimum level distance
    /// (from V79) and/or futures contracts (from V87): an `upsert-market` carrying them applies only from
    /// `--effective-at`, at least seven days after the notice is logged, with each spread rate from its
    /// launch rate to twice it, the margin requirement at or above launch's, the weekend margin from 0,
    /// none, to 10000 bps, which each margin band charges at least over the market's weekend gap, price
    /// rules no looser than launch's, and the minimum level distance from its launch value to twice it.
    /// Before V87 tighter price rules need no notice, and from V87 contracts added after the last need none.
    /// It replaces that market's pending notice.
    AnnounceListing {
        market: MarketId,
        /// A TOML market spec whose spread bands a later `upsert-market` applies, such as the file it
        /// will carry.
        #[arg(long)]
        spreads_from: Option<PathBuf>,
        /// A TOML market spec whose margin bands a later `upsert-market` applies.
        #[arg(long)]
        margins_from: Option<PathBuf>,
        #[arg(long, allow_negative_numbers = true)]
        markup_bps: Option<i64>,
        /// From V60, the market's new weekend margin rate, 0 for none.
        #[arg(long)]
        weekend_margin_bps: Option<i64>,
        /// From V76, a TOML market spec whose price rules a later `upsert-market` applies.
        #[arg(long)]
        price_rules_from: Option<PathBuf>,
        /// From V79, how far beyond its reference price a take profit or stop loss must lie, in bps.
        #[arg(long)]
        min_level_distance_bps: Option<i64>,
        /// From V87, a TOML market spec whose futures contracts a later `upsert-market` applies.
        #[arg(long)]
        contracts_from: Option<PathBuf>,
        /// From V97, a TOML market spec whose guaranteed stop a later `upsert-market` applies.
        #[arg(long)]
        guaranteed_stop_from: Option<PathBuf>,
        /// When the new values may apply from, in RFC 3339 (`2027-01-01T00:00:00Z`).
        #[arg(long)]
        effective_at: DateTime<Utc>,
    },
    /// Rotate the operator key to the key at `address` (from V35), and, once the log records the operator's
    /// ML-DSA-65 key, to the ML-DSA-65 key in `--new-pq-key-file`, which may replace that half alone. The old pair
    /// signs nothing from seven days after the rotation is logged; sign later commands with `--rotated` and the
    /// new pair.
    RotateOperator {
        address: AccountId,
        /// The new ML-DSA-65 key's file, as `pq-keygen` wrote it. The command opens it under its passphrase and
        /// checks the key signs, so that the rotation names a key the operator holds.
        #[arg(long)]
        new_pq_key_file: Option<PathBuf>,
        /// A file whose first line is the new key file's passphrase, read in place of the terminal.
        #[arg(long, requires = "new_pq_key_file")]
        new_pq_passphrase_file: Option<PathBuf>,
    },
    /// Write a new ML-DSA-65 key for the operator into `out`, encrypted under a passphrase the terminal asks for
    /// twice (or `--pq-passphrase-file` holds), and print its public key, for `operator.pq_public_key`, and its id.
    /// It refuses to overwrite a file.
    PqKeygen { out: PathBuf },
    /// Record the MONKEY emission schedule, which a log takes once: period 0 starts at `--start`,
    /// no earlier than the node sequences the command, with `--period-budget` base units.
    InitEmissions {
        /// When period 0 starts, in RFC 3339 (`2027-01-01T00:00:00Z`).
        #[arg(long)]
        start: DateTime<Utc>,
        /// Period 0's budget in MONKEY base units (18 decimals); budgets halve every 182.5 days.
        #[arg(long)]
        period_budget: TokenUnits,
    },
    /// Record the MONKEY staking config, which a log takes once: epoch 0 starts at `--start`, no
    /// earlier than the node sequences the command, with the house NAV `--liquidity-floor`, epochs
    /// of `--epoch-ms` milliseconds, and the unstake `--cooldown-ms` the staking contract enforces.
    /// Before it signs, it reads the contract's epoch and cooldown through the config's custody
    /// providers and refuses values that are not the contract's; the node checks them again.
    InitStaking {
        /// When epoch 0 starts, in RFC 3339 (`2027-01-01T00:00:00Z`).
        #[arg(long)]
        start: DateTime<Utc>,
        /// House NAV at or below this distributes nothing, in whole units.
        #[arg(long)]
        liquidity_floor: engine_core::Fixed,
        /// One epoch's length in milliseconds.
        #[arg(long)]
        epoch_ms: Millis,
        /// The unstake cooldown the staking contract enforces, in milliseconds.
        #[arg(long)]
        cooldown_ms: Millis,
        /// A secrets bundle, as `deliver-secrets` takes it, whose keys fill the custody providers'
        /// URLs for the read of the contract: needed when the config's providers name delivered keys.
        #[arg(long)]
        secrets_file: Option<PathBuf>,
    },
    /// Adopt a close-spread ceiling for a market (from V40): the most its closes may pay, whatever
    /// the parameters do. A new market's ceiling applies from `--effective-at`, at least seven days
    /// after the command is logged; an adopted ceiling can only be lowered, never raised. From V52 a
    /// ceiling covers the market's launch close charge, and one for a market not yet listed names
    /// the listing it binds with `--listing`.
    AdoptCloseSpreadCeiling {
        /// The market the ceiling applies to.
        #[arg(short, long)]
        market: MarketId,
        /// The most a close pays, in bps of the index.
        #[arg(long)]
        max_close_spread_bps: i64,
        /// When the adoption takes effect, in RFC 3339 (`2027-01-01T00:00:00Z`), at least seven
        /// days after the command is logged.
        #[arg(long)]
        effective_at: DateTime<Utc>,
        /// A TOML market spec: the listing the market's first listing must be, for a market not yet
        /// listed (from V52).
        #[arg(long)]
        listing: Option<PathBuf>,
    },
    /// Show `text` to every client as the operator's status notice (from V78), replacing the one in
    /// force: 1 to 280 characters of plain text, with no markup, link or line break. The node serves
    /// it signed at `/v1/notice` and on the signed stream, and it stays until `clear-notice`.
    SetNotice { text: String },
    /// Remove the status notice in force (from V78).
    ClearNotice,
    /// Set an expiry's option volatility surface (from V104), within the option bounds, and reprice its series.
    SetOptionSurface(option_surface::SurfaceArgs),
    /// From V107, set the volatility level of an underlying's binaries.
    SetBinaryVol(option_surface::VolArgs),
    /// Encrypt a secrets bundle to a node's attested one-time key, after checking its quote against
    /// the release manifest, sign it, and deliver it to `[tee.sealing.secrets]`'s listener. Secrets
    /// come from a file, never the command line.
    DeliverSecrets(secrets::DeliverArgs),
    /// Print what a node's enclave attests it holds: the sealed and running bundle versions, and the
    /// secrets it lacks. No value leaves the enclave.
    SecretsStatus(secrets::PeerArgs),
    /// Admit a successor enclave's standby key for its release, signed offline by the key that answers
    /// for it, into the file its node reads: the operator key, or a candidate's admin key for its turns.
    SignAdmission(admission::SignArgs),
}

/// Runs what the command line asks for: a secrets delivery or status read, or an admin command.
/// Error cases:
/// - see `secrets::deliver`, `secrets::status`, `admission::sign`, and `run`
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
