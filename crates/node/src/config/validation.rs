//! The checks a node config must pass once it parses: values that would fail silently or at the
//! wrong moment.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use engine_core::types::Millis;
use tracing::level_filters::LevelFilter;
use tracing::subscriber::with_default;
use tracing::{Level, enabled};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::{EnvFilter, registry};

use crate::config::feeds::venues_quoting;
use crate::config::watchers;
use crate::config::{
    AuthMode, CustodyProvider, FeedProvider, HistorySection, MIN_OPERATORS_INTERVAL, MIN_QUOTE_INTERVAL,
    MIN_STATS_INTERVAL, NodeConfig, PRODUCTION_BUILD, StatsSection, TeeProvider, Venue, VenueConnection,
};
use crate::sequencer::genesis::check_genesis;
use crate::trusted_time::{MIN_MAX_DRIFT, NO_SAMPLE_GRACE};

mod sources;

/// The least `feeds.venues.min_quote_spacing`: how often a symbol's quote budget refills after its
/// short burst. Venue message rates stay well under it, while an injected host flooding the
/// socket cannot make a feed sequence a symbol's quotes faster than 100 a second after that
/// burst, whatever the config a deployment attests.
const MIN_VENUE_QUOTE_SPACING: Duration = Duration::from_millis(10);

impl NodeConfig {
    /// Refuses every mock provider when `production` is set, whatever else the config says.
    /// Error cases:
    /// - `production` is set and `tee.provider`, `custody.provider`, or `feeds.provider` is `mock`
    pub(super) fn refuse_mocks(&self, production: bool) -> anyhow::Result<()> {
        let mocks: Vec<&str> = [
            ("tee.provider", self.tee.provider == TeeProvider::Mock),
            ("custody.provider", self.custody.provider == CustodyProvider::Mock),
            ("feeds.provider", self.feeds.provider == FeedProvider::Mock),
        ]
        .into_iter()
        .filter_map(|(key, is_mock)| is_mock.then_some(key))
        .collect();
        if production && !mocks.is_empty() {
            bail!("a production build refuses mock providers: {} set to \"mock\"", mocks.join(", "));
        }
        if production && self.standby.as_ref().is_some_and(|standby| standby.danger_accept_invalid_certs) {
            bail!(
                "a production build refuses standby.danger_accept_invalid_certs: stream frame signatures are the authenticity boundary, but TLS verification stays on"
            );
        }
        if production
            && self
                .tee
                .sealing
                .as_ref()
                .and_then(|sealing| sealing.handover.as_ref())
                .is_some_and(|handover| handover.danger_accept_invalid_certs)
        {
            bail!(
                "a production build refuses tee.sealing.handover.danger_accept_invalid_certs: the log's signed checkpoints are the authenticity boundary, but TLS verification stays on"
            );
        }
        Ok(())
    }

    /// Refuses, when `production` is set, a genesis market its venues cannot price. Every venue is
    /// reached over TLS that ends in the enclave, the only sources that may set a price, so a market
    /// with an instrument fewer of them quote than its `min_sources` has no price whenever the
    /// market prices from that instrument. It reads the genesis listings, which every config of a
    /// log carries: a market listed or relisted after genesis is left to the `market_unfed`,
    /// `market_no_price`, and `futures_roll_overdue` alerts, and a release after a relisting that
    /// lowers `min_sources` or rolls past a contract still keeps what genesis needs.
    ///
    /// A futures market's contract that a later one in its list replaced at or before `[feeds.venues] quoted_from`
    /// is exempt, as it serves only the price history's backfill. The cutoff is the config's own, so no clock is read
    /// and a host's cannot skip the check for a contract still in force; with none set every contract is asked.
    /// Error cases:
    /// - `production` is set and an instrument a genesis market's listing names is quoted by fewer
    ///   venues than its `min_sources` (see `venues_quoting`)
    pub fn refuse_unmet_min_sources(&self, production: bool) -> anyhow::Result<()> {
        if !production {
            return Ok(());
        }
        let cutoff = self.feeds.venues.as_ref().and_then(|venues| venues.quoted_from).map(|at| at.timestamp_millis());
        // The mock feed's sources are refused by `refuse_mocks`, and none of them is a venue.
        let connections = match (&self.feeds.venues, self.feeds.provider) {
            (Some(venues), FeedProvider::Venues) => venues.connections.as_slice(),
            _ => &[],
        };
        let unmet: Vec<String> = self
            .genesis
            .markets
            .iter()
            // A knock-out market takes its underlying's quotes in the engine, so no venue quotes it.
            .filter(|market| market.knock_out.is_none())
            .flat_map(|market| {
                let (id, symbol, needed) = (market.id, &market.symbol, market.price_rules.min_sources);
                let live = left_in_force(market, cutoff);
                venues_quoting(connections, &live)
                    .into_iter()
                    .filter(|(_, by)| by.len() < needed)
                    .map(|(contract, by)| {
                        let contract = contract.map(|c| format!(" contract {c}")).unwrap_or_default();
                        let names: Vec<&str> = by.iter().copied().collect();
                        let has = if by.is_empty() {
                            "no venue".into()
                        } else {
                            format!("{} ({})", by.len(), names.join(", "))
                        };
                        format!("market {id} ({symbol}){contract} has {has} of {needed}")
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        ensure!(
            unmet.is_empty(),
            "a production build refuses a genesis market that fewer venues quote than its min_sources, since only \
             a source reached over TLS may set a price: {}",
            unmet.join("; ")
        );
        Ok(())
    }

    /// Checks a vendor whose backfill is set reads one key: the backfill authenticates every market of a
    /// vendor with a single key, so its connections must name the same one.
    /// Error cases:
    /// - the backfill is enabled with a `massive` or `alpaca` section and the venue's connections name
    ///   different keys or key pairs
    pub(super) fn check_one_backfill_key(&self) -> anyhow::Result<()> {
        let Some(backfill) = self.history.marks.as_ref().and_then(|marks| marks.backfill.as_ref()) else {
            return Ok(());
        };
        let connections = self.feeds.venues.iter().flat_map(|venues| venues.connections.iter());
        for venue in [Venue::Massive, Venue::Alpaca]
            .into_iter()
            .filter(|venue| backfill.enabled && backfill.vendor(*venue).is_some())
        {
            let keys: BTreeSet<String> = connections
                .clone()
                .filter(|conn| conn.venue == venue)
                .map(|conn| format!("{:?} {:?} {:?}", conn.api_key_env, conn.api_key_secret, conn.key_pair))
                .collect();
            ensure!(
                keys.len() <= 1,
                "the {} backfill reads one key, but its connections name {} different ones",
                venue.name(),
                keys.len()
            );
        }
        Ok(())
    }

    /// Refuses, when `production` is set, an enabled vendor backfill whose venue has no connection
    /// naming a delivered key to read the bars with: it would seed nothing, silently.
    /// Error cases:
    /// - `production` is set, the backfill is enabled with a `massive` or `alpaca` section, and no
    ///   connection of that venue names `api_key_secret` (Massive) or a `key_pair` of delivered secrets (Alpaca)
    pub fn refuse_unkeyed_backfills(&self, production: bool) -> anyhow::Result<()> {
        let Some(backfill) = self.history.marks.as_ref().and_then(|marks| marks.backfill.as_ref()) else {
            return Ok(());
        };
        if !production || !backfill.enabled {
            return Ok(());
        }
        let connections = self.feeds.venues.iter().flat_map(|venues| venues.connections.iter());
        for venue in [Venue::Massive, Venue::Alpaca] {
            let keyed = |conn: &VenueConnection| match venue {
                Venue::Alpaca => conn.key_pair.as_ref().is_some_and(|pair| pair.key_id_secret.is_some()),
                _ => conn.api_key_secret.is_some(),
            };
            ensure!(
                backfill.vendor(venue).is_none() || connections.clone().any(|conn| conn.venue == venue && keyed(conn)),
                "history.marks.backfill.{} is set but no {} connection names the delivered key it reads with",
                venue.name(),
                venue.name()
            );
        }
        Ok(())
    }

    /// Checks values that parse but would fail silently or at the wrong moment.
    /// Error cases:
    /// - `logging.level` is not a valid filter directive, or one that disables the node's errors
    /// - `node.tick`, `node.checkpoint_every`, `node.segment_commands`, `feeds.interval`,
    ///   `time.max_drift`, `time.interval`, or an `api` timeout is zero, `time.max_drift` is under
    ///   `trusted_time::MIN_MAX_DRIFT`, or `time.interval` plus twice `time.max_drift` is not under 60s
    /// - `api.heartbeat_interval` is over `engine_wire::MAX_HEARTBEAT_INTERVAL_MS`
    /// - `[snapshots]` pins a signer with a zero `pq_key_id`
    /// - `api.heartbeat_interval` or `api.operators_interval` is under one second, or the latter is not under
    ///   `custody.evm.finality_stalled_after` when a registry lens is set
    /// - `api.quote_interval` is under 100 ms
    /// - `api.stats_interval` or `api.stats_light_interval` is under one second, or too long to count in
    ///   milliseconds
    /// - `node.auth` is `none` with a TEE or custody provider other than `mock`
    /// - `tee.provider` is not `mock` and `operator.public_key` is a published test key (see
    ///   `refuse_test_keys`)
    /// - `[alerts.critical]` is missing with a TEE or custody provider other than `mock`
    /// - `feeds.venues` is missing for `provider = "venues"`, fails validation, or has a
    ///   `min_quote_spacing` outside `10ms..feeds.venues.timeout`
    /// - `time.servers` has fewer than two servers, lists a public key twice, or has an address
    ///   that is not `host:port`
    /// - `api.fresh_accounts.per_client` is not below `shared` in both rate and burst
    /// - `api.allowed_origins` lists a wildcard, a malformed origin, or one twice (see
    ///   `validate_origins`)
    /// - `history.retention` is zero, or too long to count in milliseconds
    /// - `[history.marks]` fails validation (see `MarksSection::validate`)
    /// - `[stats]` fails validation (see `StatsSection::validate`)
    /// - the custody section does not match its provider (see `validate_custody`)
    /// - `operator.public_key` or `custody.vault` does not parse
    /// - genesis lists a market id, a market symbol, or a benchmark name twice
    /// - the engine would reject a genesis command (see `check_genesis`)
    /// - `[api.tls.acme]` fails validation (see `AcmeSection::validate`)
    /// - `[api.proxy_protocol]` fails validation (see `ProxyProtocolSection::validate_in`)
    /// - `[tee.sealing]` fails validation (see `validate_sealing`)
    /// - `[archive]` fails validation (see `ArchiveSection::validate` and `ArchiveSection::validate_window`)
    /// - a field names a secret no listener can receive (see `validate_secrets`)
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        if let Some(access) = &self.access {
            access.validate()?;
            if self.tee.provider != TeeProvider::Mock {
                ensure!(access.endpoint.attested()?.scheme() == "https", "access HTTP fixtures require the mock TEE");
            }
        }
        if let Some(benchmarks) = &self.benchmarks {
            benchmarks.validate(self)?;
        }
        if let Some(binary_vol) = &self.binary_vol {
            binary_vol.validate(self)?;
        }
        if let Some(archive) = &self.archive {
            archive.validate(self.tee.provider == TeeProvider::Mock)?;
            archive.validate_window(
                self.daily_snapshots.is_some(),
                self.history.retention,
                crate::config::PRODUCTION_BUILD,
            )?;
        }
        self.tee.validate()?;
        self.validate_sealing()?;
        self.validate_secrets()?;
        let filter = EnvFilter::try_new(&self.logging.level).context("logging.level")?;
        // A word that is not a level, such as "warning", parses as a target and hides every alert.
        ensure!(
            enables_node_errors(&self.logging.level, filter),
            "logging.level must enable at least \"error\" for engine_node and every module in it"
        );
        if self.node.tick.is_zero()
            || self.node.checkpoint_every == 0
            || self.node.segment_commands == 0
            || self.feeds.interval.is_zero()
        {
            bail!("node.tick, node.checkpoint_every, node.segment_commands, and feeds.interval must be non-zero");
        }
        match &self.feeds.venues {
            Some(venues) => {
                venues.validate().context("feeds.venues")?;
                // Silence is checked once a spacing, so a longer spacing would outlast the timeout.
                ensure!(
                    venues.min_quote_spacing < venues.timeout,
                    "feeds.venues.min_quote_spacing must be shorter than feeds.venues.timeout"
                );
                // The pace a symbol's quotes sequence at, so an injected flood of venue messages
                // cannot amplify sequencer load past a hundred quotes a second per symbol.
                ensure!(
                    venues.min_quote_spacing >= MIN_VENUE_QUOTE_SPACING,
                    "feeds.venues.min_quote_spacing must be at least {MIN_VENUE_QUOTE_SPACING:?}, \
                     so a symbol's quotes sequence at most 100 times a second"
                );
            }
            None if self.feeds.provider == FeedProvider::Venues => {
                bail!("feeds.provider = \"venues\" needs [feeds.venues]")
            }
            None => {}
        }
        if [self.api.handshake_timeout, self.api.read_timeout, self.api.send_timeout].iter().any(Duration::is_zero) {
            anyhow::bail!("api.handshake_timeout, api.read_timeout, and api.send_timeout must be non-zero");
        }
        // A shorter interval would have every signed subscriber sign heartbeats faster than a client
        // needs them.
        ensure!(self.api.heartbeat_interval >= Duration::from_secs(1), "api.heartbeat_interval must be at least 1s");
        // Every heartbeat is an ML-DSA chain point, and a frame verifier that does not know this interval
        // waits for one at most the longest a server may run and its grace.
        ensure!(
            self.api.heartbeat_interval <= Duration::from_millis(engine_wire::MAX_HEARTBEAT_INTERVAL_MS),
            "api.heartbeat_interval must be at most {}ms, the longest a frame verifier allows between ML-DSA chain points",
            engine_wire::MAX_HEARTBEAT_INTERVAL_MS
        );
        // Every quote read runs on the sequencer's thread, so the interval bounds how much of it
        // one connection can take.
        ensure!(self.api.quote_interval >= MIN_QUOTE_INTERVAL, "api.quote_interval must be at least 100ms");
        ensure!(self.api.stats_interval >= MIN_STATS_INTERVAL, "api.stats_interval must be at least 1s");
        StatsSection::millis(self.api.stats_interval).context("api.stats_interval")?;
        ensure!(self.api.stats_light_interval >= MIN_STATS_INTERVAL, "api.stats_light_interval must be at least 1s");
        StatsSection::millis(self.api.stats_light_interval).context("api.stats_light_interval")?;
        ensure!(self.api.operators_interval >= MIN_OPERATORS_INTERVAL, "api.operators_interval must be at least 1s");
        if let Some(evm) =
            self.custody.evm.as_ref().filter(|evm| evm.staking.as_ref().is_some_and(|s| s.registry.lens.is_some()))
        {
            ensure!(
                self.api.operators_interval < evm.finality_stalled_after,
                "api.operators_interval must be under custody.evm.finality_stalled_after, or the operator list is stale between reads"
            );
        }
        self.api.validate_origins()?;
        self.api.validate_fresh_accounts()?;
        self.api.validate_proxy_protocol()?;
        if let Some(tls) = &self.api.tls {
            tls.acme.validate(self.tee.provider)?;
        }
        // Unsigned requests let anyone act for any account, so they never run beside a real
        // enclave or real funds.
        if self.node.auth == AuthMode::None
            && (self.tee.provider != TeeProvider::Mock || self.custody.provider != CustodyProvider::Mock)
        {
            anyhow::bail!("node.auth = \"none\" needs tee.provider and custody.provider both \"mock\"");
        }
        self.refuse_test_keys()?;
        ensure!(
            !self.tee.use_published_mock_key || self.tee.provider == TeeProvider::Mock,
            "tee.use_published_mock_key requires tee.provider = \"mock\""
        );
        if self.time.max_drift.is_zero() || self.time.interval.is_zero() {
            anyhow::bail!("time.max_drift and time.interval must be non-zero");
        }
        // A round counts a sample only if it is a second narrower than the bound, so a narrower bound would
        // refuse an honest round's.
        ensure!(
            self.time.max_drift >= MIN_MAX_DRIFT,
            "time.max_drift must be at least {MIN_MAX_DRIFT:?}, to leave a sample room for a reply of one second's \
             radius, its round trip and the clock's own second"
        );
        // A round waits up to `max_drift` for a silent server, so a sample may be that old when it
        // arrives, and the next may come `interval`, or `max_drift` and its share of a second, which is
        // no longer than `interval`, plus `max_drift` later. All of it must fit in the grace, or a node
        // with one silent server halts while the others agree.
        let round = self.time.interval.saturating_add(self.time.max_drift.saturating_mul(2));
        if round >= NO_SAMPLE_GRACE {
            anyhow::bail!("time.interval plus twice time.max_drift must be under {NO_SAMPLE_GRACE:?}");
        }
        // One server, or one key listed twice, would let a single operator set the time.
        let servers = &self.time.servers;
        if servers.len() < 2 {
            anyhow::bail!("time.servers needs at least two servers, so that more than one must agree");
        }
        if servers.iter().enumerate().any(|(i, a)| servers[..i].iter().any(|b| a.public_key == b.public_key)) {
            anyhow::bail!("time.servers lists the same public key twice");
        }
        if let Some(s) = servers.iter().find(|s| !is_host_port(&s.address)) {
            anyhow::bail!("time.servers address {:?} is not host:port", s.address);
        }
        self.alerts.outbox.validate()?;
        self.alerts.outbox.validate_location(&self.node.log_dir)?;
        self.alerts.storage.validate()?;
        self.history.retention_ms().context("history.retention")?;
        if let Some(marks) = &self.history.marks {
            marks.validate(PRODUCTION_BUILD).context("history.marks")?;
            self.check_one_backfill_key().context("history.marks.backfill")?;
        }
        self.stats.validate()?;
        if let Some(snapshots) = &self.snapshots {
            // A zero id is no key's, so the pin would match no cache and every start would replay the whole log.
            ensure!(
                snapshots.trusted_signers.iter().all(|pin| !pin.pq_key_id.is_zero()),
                "[snapshots] trusted_signers names a zero pq_key_id: each pin names its enclave's ML-DSA-65 key id \
                 from its attestation"
            );
        }
        if let Some(daily) = &self.daily_snapshots {
            daily.validate(self.archive.is_some(), self.history.retention)?;
            // A start removes the files in it named as snapshots but unlisted, as recovery caches are named, and
            // a snapshot's publication replaces its `manifest.jsonl`, as the log's is named.
            let dir = resolved(&daily.dir)?;
            let snapshots = self.snapshots.as_ref().map(|snapshots| &snapshots.dir);
            for other in [&self.node.log_dir, &self.history.dir, &self.alerts.outbox.dir].into_iter().chain(snapshots) {
                if resolved(other)? == dir {
                    bail!("[daily_snapshots] dir must be a directory of its own, but is {}", other.display());
                }
            }
        }
        self.validate_custody()?;
        self.validate_carry()?;
        self.validate_checkpoints()?;
        self.validate_log_heads()?;
        self.validate_liveness()?;
        self.validate_availability()?;
        self.validate_price_vote()?;
        self.validate_replay_dispute()?;
        watchers::validate(&self.watchers, PRODUCTION_BUILD)?;
        self.validate_seed_relay()?;
        // Without a Critical webhook, Critical alerts reach only the node's own log, so a node
        // beside a real enclave or real funds must have one.
        if self.alerts.critical.is_none()
            && (self.tee.provider != TeeProvider::Mock || self.custody.provider != CustodyProvider::Mock)
        {
            anyhow::bail!(
                "[alerts.critical] is required unless tee.provider and custody.provider are both \"mock\": \
                 without it Critical alerts page no one"
            );
        }
        // The engine replaces a market or benchmark rate set twice, so a repeated id or name would
        // silently drop the earlier entry, and a repeated symbol would name two markets.
        let markets = &self.genesis.markets;
        if let Some(id) = repeated(markets.iter().map(|m| m.id)) {
            bail!("genesis lists market {id} twice");
        }
        if let Some(symbol) = repeated(markets.iter().map(|m| m.symbol.as_str())) {
            bail!("genesis lists market symbol {symbol} twice");
        }
        if let Some(name) = repeated(self.genesis.benchmarks.iter().map(|b| b.name.as_str())) {
            bail!("genesis lists benchmark {name} twice");
        }
        // Markets listed at genesis need an adopted close-spread ceiling each: the engine refuses
        // an incomplete registry, and a log without one runs `V40` uncapped. (The engine's genesis
        // check names the offending entry.)
        if !self.genesis.markets.is_empty() && self.genesis.close_spread_ceilings.is_empty() {
            bail!("genesis lists markets but no close-spread ceilings");
        }
        if let Some(id) = repeated(self.genesis.close_spread_ceilings.iter().map(|c| c.market)) {
            bail!("genesis lists a close-spread ceiling for market {id} twice");
        }
        // From `V114` binary parameters name only listed markets, which the engine checks of a change but not of the
        // first parameters, set before genesis lists its markets.
        let binaries = self.genesis.params.binaries.iter().flat_map(|binaries| &binaries.underlyings);
        if let Some(terms) = binaries.into_iter().find(|terms| !markets.iter().any(|market| market.id == terms.market))
        {
            bail!("genesis.params.binaries names market {}, which genesis does not list", terms.market);
        }
        // Genesis is all or nothing, so a command the engine would refuse fails the load.
        check_genesis(&self.client_auth()?, self.operator()?, &self.genesis)
    }
}

impl HistorySection {
    /// The retention in milliseconds, the unit of sequenced time.
    /// Error cases:
    /// - the retention is zero, which would empty the index at every write
    /// - it is too long to count in milliseconds
    pub fn retention_ms(&self) -> anyhow::Result<Millis> {
        ensure!(!self.retention.is_zero(), "must be non-zero");
        Millis::try_from(self.retention.as_millis()).context("too long")
    }
}

/// Whether `filter`, parsed from `level`, enables error events from every module of the node, as
/// every Critical alert is one: it enables them for the crate, and no static directive in `level`
/// turns off a target inside it.
fn enables_node_errors(level: &str, filter: EnvFilter) -> bool {
    let turns_off_a_module =
        level.split(',').filter_map(|directive| directive.rsplit_once('=')).any(|(spec, level)| {
            let (target, selector) = spec.split_once('[').unwrap_or((spec, ""));
            let target = target.trim();
            // A target matches every event target it prefixes, so `engine_node:` reaches every module.
            let in_node = "engine_node::".starts_with(target) || target.starts_with("engine_node::");
            // A span name or a field value makes a directive dynamic: it can enable events in its
            // scope, never disable what the static directives enable.
            let (span, fields) = selector.split_once('{').unwrap_or((selector.trim_end_matches(']'), ""));
            let dynamic = !span.trim().is_empty() || fields.contains('=');
            in_node && !dynamic && level.trim().parse::<LevelFilter>().is_ok_and(|level| level == LevelFilter::OFF)
        });
    !turns_off_a_module && with_default(registry().with(filter), || enabled!(target: "engine_node", Level::ERROR))
}

/// The first item `items` repeats, if any.
fn repeated<T: Ord + Copy>(items: impl IntoIterator<Item = T>) -> Option<T> {
    let mut seen = BTreeSet::new();
    items.into_iter().find(|item| !seen.insert(*item))
}

/// Whether `address` is a non-empty host, a colon, and a port number.
fn is_host_port(address: &str) -> bool {
    address.rsplit_once(':').is_some_and(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok())
}

/// `path` made absolute, with every symbolic link in the part of it that exists resolved: the directory a
/// write to it lands in, whether or not the rest of it exists yet.
/// Error cases:
/// - the working directory cannot be read, or a part of `path` that exists cannot be resolved
pub(super) fn resolved(path: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut existing = absolute.as_path();
    let mut rest = Vec::new();
    while !existing.try_exists()? {
        let Some((parent, name)) = existing.parent().zip(existing.file_name()) else { break };
        rest.push(name);
        existing = parent;
    }
    let real = existing.canonicalize().with_context(|| format!("resolving {}", existing.display()))?;
    Ok(rest.iter().rev().fold(real, |path, name| path.join(name)))
}

/// `market`'s listing with a futures market's contracts cut to the one in force at `cutoff`, the last whose roll time
/// is at or before it, and those after it; all of them with no cutoff.
fn left_in_force(market: &engine_core::market::MarketSpec, cutoff: Option<Millis>) -> engine_core::market::MarketSpec {
    let start = cutoff
        .map_or(0, |cutoff| market.contracts.iter().rposition(|c| c.from.timestamp_millis() <= cutoff).unwrap_or(0));
    engine_core::market::MarketSpec { contracts: market.contracts[start..].to_vec(), ..market.clone() }
}
