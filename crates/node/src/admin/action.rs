//! The admin commands `engine admin` takes, as the command line names them.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use clap::{ArgAction, Subcommand};
use engine_core::emissions::TokenUnits;
use engine_core::types::{AccountId, MarketId, Millis};

use crate::admin::{admission, option_surface, registration, secrets, take_over};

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
        /// From V112, a TOML parameters file whose `[pre_open]` windows a later `set-params` applies.
        #[arg(long)]
        pre_open_from: Option<PathBuf>,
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
    /// Give notice of a listed market's new spread bands, margin bands and/or financing markup, in bps a year (from
    /// V52), weekend margin (from V60), price rules (from V76), minimum level distance (from V79), futures contracts
    /// (from V87) and/or sources (from V122): an `upsert-market` carrying them applies only from `--effective-at`, at
    /// least seven days after the notice is logged, with each spread rate from its launch rate to twice it, the margin
    /// requirement at or above launch's, the weekend margin from 0, none, to 10000 bps, which each margin band charges
    /// at least over the market's weekend gap, price rules no looser than launch's, and the minimum level distance from
    /// its launch value to twice it. Before V87 tighter price rules need no notice, and from V87 a contract added after
    /// the last needs none, except on a market whose listing names sources, where the listing must map the new contract
    /// to them. It replaces that market's pending notice.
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
        /// From V122, a TOML market spec whose sources a later `upsert-market` applies.
        #[arg(long)]
        sources_from: Option<PathBuf>,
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
    /// Sign, with both halves of an admin key pair, its authorization of a candidate's registration in the operator
    /// registry the config names, offline, and print what `register` takes: the pair's ML-DSA-65 public key and both
    /// signatures over the digest naming the candidate, the pair and the key's next nonce.
    SignRegistration(registration::RegistrationArgs),
    /// Sign offline, with both halves of an admin key pair, the hand-over of a reserved defence to a new defender, and
    /// print what `takeOver` takes. The member a checkpoint identifies signs it to defend its own checkpoint.
    SignTakeOver(take_over::TakeOverArgs),
}
