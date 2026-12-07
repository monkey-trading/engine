//! The binary options volatility worker: a separate operator service, like the benchmark publisher worker, that signs
//! with the operator key and keeps each underlying's 30-day volatility level set: every underlying the node shows a
//! range for, which includes one the terms have dropped while strikes on it are listed, as far as `[binary_vol]` names
//! its source currency. It shares the key and its nonce with the benchmark worker and hand-signed changes, so it reads
//! the nonce just before it signs and signs again, a few times at most, when another signer took it. Every `interval`, and
//! sooner when a level's staleness leaves less than three sets' time, it reads the source, clamps the reading into what
//! `GET /v1/binaries` says a set may take now (the underlying's bounds and its steps over the minute and the hour), waits
//! out the engine's minimum time between sets, and signs `SetBinaryVol`. It keeps no state of its own: the level in
//! force and when it was set are the engine's, read from the node, so a restarted worker resumes from them. A reading
//! that cannot be a real level is never signed. Failures page `binary_vol_sync_failed` and `binary_vol_source_implausible`
//! and are retried with a backoff; each clears on the next success. Its dev scenario is
//! `cargo test -p engine-node dev_scenario_binary_vol_worker`.

#[cfg(test)]
mod nonce_tests;
mod plan;
mod source;

use std::time::Duration;

use anyhow::{Context, bail, ensure};
use engine_core::auth::Operator;
use engine_core::binary::VolChange;
use engine_core::command::{AdminCommand, AdminRequest};
use engine_core::event::Event;
use engine_core::types::{MAX_STAMP_MS, MarketId, Millis};
use hyper::Method;
use tokio::time::{Instant, sleep_until};
use tracing::{info, warn};

use self::plan::{Plan, Sanity, Underlying, View, kept, resolve_unkept};
use crate::admin::input::NonceView;
use crate::admin::{AdminSigner, EXPIRES_IN_MS, NodeApi, call, retry_nonce_conflict, submit};
use crate::benchmarks;
use crate::config::{BinaryVolSection, NodeConfig};

/// The first retry after a failed pass waits this long, and each failure doubles it, up to `interval`.
const FIRST_RETRY: Duration = Duration::from_secs(1);
/// The wait after a pass that clamped a reading, so the level walks to it by the steps the engine allows.
const CLAMPED_RETRY: Duration = Duration::from_secs(30);

/// Keeps the levels set, once without `watch`, or until stopped with it.
/// Error cases:
/// - no `[binary_vol]` in the config, a clock outside the supported timestamps, or client setup failure
/// - without `watch`, any failure of the one pass
pub(super) async fn run(
    cfg: &NodeConfig,
    node: &NodeApi,
    signer: &AdminSigner,
    operator: &Operator,
    clock: impl Fn() -> Millis,
    watch: bool,
) -> anyhow::Result<AdminRequest> {
    let settings = cfg.binary_vol.as_ref().context("sync-binary-vol needs [binary_vol] in the config")?;
    let client = benchmarks::client()?;
    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);
    let mut last = None;
    let mut failures = 0u32;
    loop {
        let now = clock();
        ensure!((0..=MAX_STAMP_MS).contains(&now), "binary options worker clock is outside supported timestamps");
        let pass = pass(settings, node, signer, operator, &client, now, &clock);
        let outcome = tokio::select! {
            biased;
            stopped = &mut shutdown, if watch => {
                stopped?;
                return last.context("binary options worker stopped before its first set");
            }
            outcome = pass => outcome,
        };
        let wait = match outcome {
            Ok(done) if !watch => return done.last.context("no underlying took a set"),
            Err(err) if !watch => return Err(err),
            Ok(done) => {
                failures = 0;
                if done.last.is_some() {
                    last = done.last;
                }
                done.next
            }
            Err(err) => {
                warn!(alert = "binary_vol_sync_failed", "binary options worker will retry: {err:#}");
                failures = failures.saturating_add(1);
                FIRST_RETRY.saturating_mul(1 << (failures.min(7) - 1)).min(settings.interval)
            }
        };
        let at = Instant::now().checked_add(wait).context("binary options retry wait cannot be represented")?;
        tokio::select! {
            biased;
            stopped = &mut shutdown, if watch => {
                stopped?;
                return last.context("binary options worker stopped before its first set");
            }
            () = sleep_until(at) => {}
        }
    }
}

/// What one pass over the underlyings did.
struct Done {
    /// The newest request the engine sequenced.
    last: Option<AdminRequest>,
    /// How long until the next pass.
    next: Duration,
}

/// One pass: reads the node's view once, then each underlying's reading, and signs what each plan sets. An underlying
/// that fails does not hold back the others; the pass fails after all were tried.
/// Error cases:
/// - the node cannot answer, or any underlying's source, plan or submission failed (each paged with its market)
async fn pass(
    settings: &BinaryVolSection,
    node: &NodeApi,
    signer: &AdminSigner,
    operator: &Operator,
    client: &reqwest::Client,
    now: Millis,
    clock: &impl Fn() -> Millis,
) -> anyhow::Result<Done> {
    let view: View = call(node, Method::GET, "/v1/binaries", None).await?;
    let sanity = Sanity { margin_bps: settings.sanity_margin_bps, max_jump_bps: settings.max_jump_bps };
    let signer = Signer { node, admin: signer, operator, clock };
    let (mut next, mut last, mut failed) = (settings.interval, None, 0);
    let (targets, unmapped) = kept(&view, &settings.underlyings);
    for market in unmapped {
        warn!(
            market,
            "market {market} has binary options whose level the node shows a range for, but [binary_vol] names no \
             source currency for it: its level is not kept"
        );
    }
    for &(underlying, currency) in &targets {
        let market = underlying.market;
        match one(settings, &signer, client, &view, underlying, currency, sanity, now).await {
            Ok((request, wait)) => {
                next = next.min(wait);
                last = request.or(last);
                info!(alert_resolved = "binary_vol_sync_failed", market, "market {market}'s level is kept");
            }
            Err(err) => {
                warn!(alert = "binary_vol_sync_failed", market, "binary options level of market {market}: {err:#}");
                failed += 1;
            }
        }
    }
    resolve_unkept(&settings.underlyings, &targets);
    ensure!(failed == 0, "{failed} underlying(s) not kept");
    // A failed pass pages without a market, which only a whole pass resolves.
    info!(alert_resolved = "binary_vol_sync_failed", "every level the node shows a range for is kept");
    Ok(Done { last, next })
}

/// What signs and sends a level.
struct Signer<'a, C: Fn() -> Millis> {
    node: &'a NodeApi,
    admin: &'a AdminSigner,
    operator: &'a Operator,
    clock: &'a C,
}

/// One underlying's turn: its request if one was sequenced, and how long until it needs another look.
/// Error cases:
/// - the source fails or reads implausibly, no range is left to set within, or the node refuses the level
#[allow(clippy::too_many_arguments)]
async fn one<C: Fn() -> Millis>(
    settings: &BinaryVolSection,
    signer: &Signer<'_, C>,
    client: &reqwest::Client,
    view: &View,
    underlying: &Underlying,
    currency: &str,
    sanity: Sanity,
    now: Millis,
) -> anyhow::Result<(Option<AdminRequest>, Duration)> {
    let market = underlying.market;
    // A level's staleness leaves room for two missed sets when it is set at a third of it.
    let refresh = underlying
        .refresh_ms()
        .map_or(settings.interval, |ms| Duration::from_millis(u64::try_from(ms).unwrap_or(0)).min(settings.interval));
    let (reading_bps, _) = source::read(settings, client, currency, now).await.context("the volatility source")?;
    match underlying.plan(reading_bps, view.now_ms, view.min_set_interval_ms, sanity) {
        Plan::NotSettable => bail!("the terms leave no range to set market {market}'s level within"),
        Plan::Implausible(reason) => {
            warn!(
                alert = "binary_vol_source_implausible",
                market, "binary options level of market {market} not set: {reason}"
            );
            bail!("{reason}")
        }
        Plan::Wait { until_ms } => {
            let wait = u64::try_from(until_ms - view.now_ms).unwrap_or(0);
            Ok((None, Duration::from_millis(wait.saturating_add(250))))
        }
        Plan::Set { level_bps, clamped } => {
            info!(alert_resolved = "binary_vol_source_implausible", market, "the volatility source reads plausibly");
            let request = signer.set(market, level_bps).await?;
            info!(market, level_bps, reading_bps, clamped, "signed binary options level sequenced");
            Ok((Some(request), if clamped { CLAMPED_RETRY.min(refresh) } else { refresh }))
        }
    }
}

impl<C: Fn() -> Millis> Signer<'_, C> {
    /// Signs `SetBinaryVol` for `market` with the operator's next nonce and sequences it. The nonce is read just before
    /// each signature, and another signer taking it first is met by signing again, a few times at most.
    /// Error cases:
    /// - the node cannot answer, the expiry overflows, the engine rejects the level, or the nonce is taken every time
    async fn set(&self, market: MarketId, level_bps: i64) -> anyhow::Result<AdminRequest> {
        let mut conflicts = 0;
        loop {
            match self.sign_once(market, level_bps).await {
                Err(err) if retry_nonce_conflict(&err, &mut conflicts, "binary options level") => {}
                done => return done,
            }
        }
    }

    /// One signature on the nonce the node gives now.
    async fn sign_once(&self, market: MarketId, level_bps: i64) -> anyhow::Result<AdminRequest> {
        let path = format!("/v1/accounts/{}/nonce", self.operator.address);
        let NonceView { next_nonce } = call(self.node, Method::GET, &path, None).await?;
        let expires_at = (self.clock)().checked_add(EXPIRES_IN_MS).context("signing time overflows")?;
        let command = AdminCommand::SetBinaryVol(VolChange { underlying: market, level_bps });
        let identity = crate::admin::recorded_identity(self.node, self.operator).await?;
        let request = self.admin.sign_admin(&identity, command, next_nonce, expires_at).await?;
        let events = submit(self.node, &request).await?;
        if let Some(reason) = events.iter().find_map(|event| match event {
            Event::AdminRejected { reason } => Some(reason),
            _ => None,
        }) {
            bail!("the engine rejected the level {level_bps}: {reason}");
        }
        Ok(request)
    }
}
