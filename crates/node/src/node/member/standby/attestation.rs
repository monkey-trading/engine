//! The attestation of a member's standby key, from which the operator in effect takes the key's ML-DSA-65
//! half. It is kept beside the sealed keys (`ATTESTATION_FILE`), so a standby side that opens serves it from the
//! member link's first answer while it is current, and quotes one first otherwise (`Attesting::open`). A task of
//! its own quotes it afresh (`refreshing`), off the member's following, which never awaits a quote or a
//! collateral fetch: once a turn, `LEAD` before each boundary, and from a day before the collateral's revocation
//! list lapses, past which a verifier refuses the quote. No refresh starts within `QUIET` of a boundary, and a
//! failed one, as one whose list does not parse, waits `RETRY_AFTER` while the last stays served; so does one
//! whose fresh list still lapses within a day. A refresh fetches its collateral afresh into the member's collateral
//! cache, which its take at the boundary reuses (`COLLATERAL_REUSE`). The serving operator's renewal keeps the file
//! current the same way, so its standby side serves a current attestation as it reopens after a handover.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};
use engine_core::types::{AccountId, Millis};
use futures_util::future::BoxFuture;
use tracing::{info, warn};

use crate::handover::evidence::{CollateralCache, Quoting};
use crate::liveness::link::Copy;
use crate::liveness::operator::PeerChecks;
use crate::seed_relay::schedule::{BOUNDARY_OFFSET, TURN_SECS};
use crate::standby_key::StandbyKeys;
use crate::standby_key::chain::StandbyDomain;
use crate::standby_key::vouch::{VouchRequest, admit, request_with};
use crate::tee::Attestor;
use crate::tee::sealing::Release;
use crate::trusted_time::TrustedClock;

/// The latest attestation of the standby key, in the sealing directory beside the sealed keys: public data,
/// whose quote carries its integrity, its quote time included (`VouchRequest::quoted_at`).
pub(crate) const ATTESTATION_FILE: &str = "standby-attestation.json";
/// How long before the served collateral's revocation list lapses the member quotes afresh.
const LAPSE_MARGIN: Duration = Duration::from_secs(24 * 60 * 60);
/// How long before each boundary the member quotes afresh: 15 minutes of a day's turn.
const LEAD: u64 = TURN_SECS / 96;
/// How long either side of a boundary no refresh starts: 5 minutes of a day's turn, longer than a quote's
/// collateral fetches may take before it and than the member retries its take after it.
const QUIET: u64 = TURN_SECS / 288;
/// How long a failed refresh waits before the next.
const RETRY_AFTER: u64 = QUIET;
/// How long the member's collateral cache reuses a fetch: from a refresh within twice `LEAD` before a
/// boundary to the take at it, and at least a minute, as before a take's first attempt.
pub(crate) const COLLATERAL_REUSE: Duration = Duration::from_secs(at_least(2 * LEAD + QUIET, 60));
/// How often the task checks whether a refresh is due.
const CHECK_EVERY: Duration = Duration::from_secs(at_least(QUIET / 10, 1));
/// How long an open waits for a quote before the member link starts with none, the task quoting again.
const OPEN_WAIT: Duration = Duration::from_secs(20);

/// A quote of the standby key's attestation at a time trusted time has reached, in milliseconds.
pub(crate) type Quote = Arc<dyn Fn(Millis) -> BoxFuture<'static, anyhow::Result<VouchRequest>> + Send + Sync>;

/// The served attestation, in Unix seconds: when it was quoted and when its collateral's revocation list lapses
/// (`None` for a quote with no collateral, a mock one, or a list that names no `nextUpdate`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Served {
    quoted: u64,
    lapses: Option<i64>,
}

/// The standby key's attestation: how it is quoted and checked, where it is kept, and the member link's copy
/// it is served on, if any.
pub(crate) struct Attesting {
    quote: Quote,
    /// The deployment and the checks a verifier holds it to, which a kept one must pass.
    checks: (StandbyDomain, PeerChecks),
    /// The key, its ML-DSA-65 key's base64, its release and the candidate it is for.
    names: (AccountId, String, Release, AccountId),
    file: PathBuf,
    copy: Option<Copy>,
    served: Option<Served>,
    /// When the task last tried to quote, in Unix seconds, whatever it serves.
    tried: Option<u64>,
}

impl Attesting {
    /// The attestation of `keys`, `candidate`'s standby keys in `domain`, quoted by `quote`, kept in `dir` and
    /// served on `copy`.
    pub(crate) fn new(
        quote: Quote,
        (keys, candidate, domain): (&StandbyKeys, AccountId, StandbyDomain),
        (provider, cpu_models): (crate::config::TeeProvider, Vec<engine_verify::CpuModel>),
        dir: &Path,
        copy: Option<Copy>,
    ) -> Self {
        let names = (keys.address(), keys.pq_public_key().to_base64(), keys.release(), candidate);
        let checks = (domain, (provider, cpu_models, keys.platform()));
        Self { quote, checks, names, file: dir.join(ATTESTATION_FILE), copy, served: None, tried: None }
    }

    /// Serves, before the member link answers, the attestation kept beside the sealed keys while it is this key's
    /// and current at `now_ms`, or else one quoted now that verifies (`checked`), waiting at most `OPEN_WAIT` for
    /// it: with none, the link starts without one, and the task quotes again after `RETRY_AFTER`.
    pub(crate) async fn open(&mut self, now_ms: Millis) {
        let now = seconds(now_ms);
        match self.kept(now) {
            Ok(request) => {
                info!(key = %request.key, quoted = request.quoted_at(), "serving the attestation kept beside the seal");
                return self.publish(&request);
            }
            Err(e) => info!("quoting the standby key's attestation, as none kept is current: {e:#}"),
        }
        self.tried = Some(now);
        match tokio::time::timeout(OPEN_WAIT, (self.quote)(now_ms)).await {
            Ok(quoted) => self.serve_checked(quoted, now),
            Err(_) => warn!("no quote of the standby key's attestation within {OPEN_WAIT:?}: the task quotes again"),
        }
    }

    /// Quotes the attestation afresh at `now_ms` once `refresh_due`, serving it once it verifies (`checked`).
    pub(crate) async fn step(&mut self, now_ms: Millis) {
        let now = seconds(now_ms);
        if !refresh_due(self.served, self.tried, now) {
            return;
        }
        self.tried = Some(now);
        let quoted = (self.quote)(now_ms).await;
        self.serve_checked(quoted, now);
    }

    /// Serves `quoted` once it is a quote that verifies at `now` (`checked`); otherwise keeps serving the last.
    fn serve_checked(&mut self, quoted: anyhow::Result<VouchRequest>, now: u64) {
        match quoted.and_then(|request| self.checked(&request, now).map(|()| request)) {
            Ok(request) => self.serve(request),
            Err(e) => {
                warn!("quoting the standby key's attestation failed, so the member serves the one it holds: {e:#}")
            }
        }
    }

    /// Whether `request` verifies at `now` as a verifier holds it, and names this key, its ML-DSA-65 key, release
    /// and candidate.
    /// Error cases:
    /// - it does not verify, or names another key, release or candidate
    fn checked(&self, request: &VouchRequest, now: u64) -> anyhow::Result<()> {
        let (domain, (provider, cpu_models, platform)) = &self.checks;
        let at = i64::try_from(now).context("a time past the clock")?;
        let (release, _) = admit(request, domain, (*provider, cpu_models, platform), at)?;
        let (key, pq, own, candidate) = &self.names;
        let names = (request.key, &request.pq_public_key, release, request.candidate);
        ensure!(names == (*key, pq, *own, *candidate), "the attestation is of another key, release or candidate");
        Ok(())
    }

    /// The attestation kept beside the sealed keys, once it verifies at `now` as a verifier holds it, names this
    /// key, its ML-DSA-65 key, release and candidate, and is current: quoted no later than `now`, by the expiry its
    /// quote binds, and not `stale`.
    /// Error cases:
    /// - none is kept, it does not parse or verify, names another key, was quoted later than `now`, or is due a
    ///   refresh
    fn kept(&self, now: u64) -> anyhow::Result<VouchRequest> {
        let bytes = std::fs::read(&self.file).with_context(|| format!("reading {}", self.file.display()))?;
        let request: VouchRequest = serde_json::from_slice(&bytes).context("parsing the kept attestation")?;
        self.checked(&request, now).context("the kept attestation")?;
        let (quoted, lapses) = (request.quoted_at(), request.evidence.lapses_at()?);
        ensure!(quoted <= now, "the kept attestation was quoted at {quoted}, after {now}");
        ensure!(!stale(Served { quoted, lapses }, now), "the kept attestation is due a refresh");
        Ok(request)
    }

    /// Serves `request` and keeps it beside the sealed keys.
    fn serve(&mut self, request: VouchRequest) {
        self.publish(&request);
        let written = serde_json::to_vec(&request).context("encoding the attestation");
        if let Err(e) = written.and_then(|bytes| crate::tee::sealing::write_replacing(&self.file, &bytes)) {
            warn!("keeping the standby key's attestation beside its seal failed: {e:#}");
        }
    }
}

impl Attesting {
    /// Serves `request` on the member link. A collateral whose revocation list does not parse is served as lapsed,
    /// so the next try is due after `RETRY_AFTER`.
    fn publish(&mut self, request: &VouchRequest) {
        let lapses = request.evidence.lapses_at().unwrap_or_else(|e| {
            warn!("reading when the quote's collateral lapses failed, so it is quoted again: {e:#}");
            Some(i64::MIN)
        });
        self.served = Some(Served { quoted: request.quoted_at(), lapses });
        if let Some(copy) = &self.copy {
            copy.attested(request);
        }
    }
}

/// Quotes `attesting` afresh whenever due at trusted time's lower bound, for as long as the standby side runs:
/// the member link's task beside it, which the member's following never awaits.
pub(crate) async fn refreshing(
    attesting: Arc<tokio::sync::Mutex<Attesting>>,
    trusted: TrustedClock,
) -> std::convert::Infallible {
    loop {
        if let Some(now) = trusted.reached_ms() {
            attesting.lock().await.step(now).await;
        }
        tokio::time::sleep(CHECK_EVERY).await;
    }
}

/// The production quote: `keys`' attestation for `candidate` in `domain`, quoted by `attestor` under `tee`'s
/// provider, processor and key-distribution service, its collateral through `collateral`.
pub(crate) fn quote(
    (keys, candidate, domain): (Arc<StandbyKeys>, AccountId, StandbyDomain),
    tee: (crate::config::TeeProvider, Option<String>, String),
    attestor: Arc<dyn Attestor>,
    collateral: Arc<CollateralCache>,
) -> Quote {
    Arc::new(move |now_ms| {
        let (keys, tee, attestor, collateral) = (keys.clone(), tee.clone(), attestor.clone(), collateral.clone());
        Box::pin(async move {
            let quoting = Quoting { provider: tee.0, processor: tee.1.as_deref(), kds_base: &tee.2 };
            let quoting = (&quoting, attestor.as_ref(), Some(collateral.as_ref()));
            request_with(quoting, &keys, &domain, candidate, now_ms).await
        })
    })
}

/// Whether the member quotes its standby key's attestation afresh at `now`, Unix seconds: outside `QUIET` of a
/// boundary and `RETRY_AFTER` past its last try (`tried`), whether or not it serves one, once it serves none or
/// the one it serves is `stale`.
pub(super) fn refresh_due(served: Option<Served>, tried: Option<u64>, now: u64) -> bool {
    let quiet = boundary_after(now).is_some_and(|boundary| {
        boundary - now < QUIET || now.saturating_sub(boundary.saturating_sub(TURN_SECS)) < QUIET
    });
    let waiting = tried.is_some_and(|tried| now < tried.saturating_add(RETRY_AFTER));
    !quiet && !waiting && served.is_none_or(|served| stale(served, now))
}

/// Whether `served` is due a fresh quote at `now`: from `LEAD` before the first boundary more than twice `LEAD`
/// after it was quoted, so a quote at most that long before a boundary serves for it, and from `LAPSE_MARGIN`
/// before its collateral lapses. A quote time with no boundary after it the clock holds is due.
fn stale(Served { quoted, lapses }: Served, now: u64) -> bool {
    let margin = i64::try_from(LAPSE_MARGIN.as_secs()).unwrap_or(i64::MAX);
    let lapsing = lapses.is_some_and(|lapses| i64::try_from(now).unwrap_or(i64::MAX).saturating_add(margin) >= lapses);
    let boundary = quoted.checked_add(2 * LEAD).and_then(boundary_after);
    boundary.is_none_or(|boundary| now.saturating_add(LEAD) >= boundary) || lapsing
}

/// The first turn boundary after `secs`, as `seed_relay::schedule::next_boundary` gives it, or `None` past the
/// clock's last.
fn boundary_after(secs: u64) -> Option<u64> {
    let turns = secs.checked_add(TURN_SECS - BOUNDARY_OFFSET)? / TURN_SECS;
    turns.checked_mul(TURN_SECS)?.checked_add(BOUNDARY_OFFSET)
}

/// `value`, or `floor` when it is less: a constant's bound that holds at every build's turn length.
const fn at_least(value: u64, floor: u64) -> u64 {
    if value > floor { value } else { floor }
}

/// `ms` in whole seconds, none before the epoch.
fn seconds(ms: Millis) -> u64 {
    u64::try_from(ms / 1000).unwrap_or(0)
}

#[cfg(test)]
mod tests;
