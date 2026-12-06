//! The node's side of the collateral relay: fetch the vendor collateral for the node's own quote
//! at boot, refresh it every `tee.collateral_refresh`, and serve the last good copy at
//! `GET /v1/attestation/collateral`.
//!
//! The host controls the network, so every input here is untrusted and bounded:
//! - the vendor's answers: each is capped at 1 MiB and 15 s, retried three times, with no redirect
//!   or proxy, over TLS to the compiled-in public roots (`Collateral`), then each item is capped
//!   again at what a vendor certificate or list can be (`RelayedCollateral::ensure_bounded`);
//! - what is fetched: a candidate replaces the served copy only if it links, names the product line
//!   `tee.processor` names, binds to this node's quote, carries a current list, and the VCEK signed
//!   the quote (`RelayedCollateral::check`); anything else is dropped. The one candidate that fails the
//!   check and is served anyway is otherwise-valid collateral whose authentic list revokes the
//!   intermediate: the relay never hides vendor data that makes a verifier refuse this node, so
//!   verifiers learn of the revocation and the Critical `collateral_revoked` pages the operator;
//! - the clock those dates are read from: a skewed clock makes the node refuse a candidate and
//!   keep the last copy, which delays a revocation but never makes a verifier accept anything,
//!   because a verifier re-checks every date on its own clock;
//! - the refresh cadence: `tee.collateral_refresh` is bounded in config, and one refresh has a
//!   deadline, so a slow vendor cannot stall the loop or make it hammer the vendor;
//! - the service URL and processor name: config, which the attestation binds by hash.
//!
//! Each refresh also checks this node's own chip, as its report and VCEK name it, against
//! `tee.cpu_models`, which a peer running this configuration holds its quote to, and the Critical
//! `cpu_model_unlisted` pages while that list does not admit it. The collateral is still served: a
//! verifier judges it against the release manifest.
//!
//! A blocked, slowed, or lying network therefore costs only staleness: the last good copy keeps
//! being served until a verifier's own date checks refuse it, and `collateral_stale` pages once the
//! list is within a day of its `nextUpdate`. It cannot make a verifier accept a chain that is not
//! the vendor's, because a verifier pins the vendor roots itself (see `engine_verify`). It can
//! delay a revocation: while the node cannot refresh, or reads a skewed clock, a list that predates
//! a new revocation stays valid until its `nextUpdate`. A revocation the node does fetch reaches
//! verifiers at the next fetch.

use std::time::Duration;

use anyhow::{Context, Result};
use axum::body::Bytes;
use engine_verify::{CpuModel, RelayedCollateral, SnpReport};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};
use tracing::{error, info, warn};

use super::fetch::Collateral;
use crate::config::TeeSection;
use crate::tee::Attestation;

/// The serialized collateral the route serves: `None` until the first refresh succeeds.
pub type Served = watch::Receiver<Option<Bytes>>;

/// How long one refresh may take in all, however many attempts its fetches make.
const REFRESH_DEADLINE: Duration = Duration::from_secs(5 * 60);
/// The longest wait before a failed refresh is tried again, when sooner than the configured cadence;
/// also the shortest wait before refreshing a list that is close to its `nextUpdate`.
const SHORT_WAIT: Duration = Duration::from_secs(5 * 60);
/// How soon a first failed refresh is tried again; each failure in a row after it doubles the wait, up
/// to `SHORT_WAIT`. Until its first refresh a node serves no collateral, and a member's check of its
/// quote, as at a turn, waits on it.
const FIRST_RETRY: Duration = Duration::from_secs(5);
/// How long a node may go without any collateral before failing fetches page, however long the
/// refresh cadence is.
const FIRST_FETCH_PAGE_AFTER: Duration = Duration::from_secs(30 * 60);
/// How close to the list's `nextUpdate` a failing refresh pages.
const STALE_WINDOW_SECS: i64 = 24 * 60 * 60;

/// The kernel's configfs-tsm provider name for an SEV-SNP guest report.
const SNP_PROVIDER: &str = "sev_guest";

/// One refresh's result: the document to serve, the list's `nextUpdate`, whether its authentic
/// list revokes the intermediate, and why `tee.cpu_models` does not admit this node's own chip, if
/// it does not.
#[derive(Debug)]
pub(super) struct Refreshed {
    pub(super) json: Bytes,
    pub(super) next_update: Option<i64>,
    pub(super) revoked: bool,
    pub(super) unlisted: Option<String>,
}

/// A node's collateral relay: what to fetch, and where the result goes.
pub struct Relay {
    quote: Vec<u8>,
    processor: String,
    /// The CPU models a peer running this configuration admits, which this node's own chip must be.
    cpu_models: Vec<CpuModel>,
    kds_base: String,
    refresh: Duration,
    served: watch::Sender<Option<Bytes>>,
}

impl Relay {
    /// A relay for `attestation`'s quote, or `None` when the provider is not SEV-SNP (a mock or TDX
    /// quote has no vendor collateral here, and the route answers 404).
    /// Error cases:
    /// - the quote cannot be decoded
    /// - the provider is `sev_guest` and the quote is not a supported SEV-SNP report
    /// - the quote is an SEV-SNP report and `tee.processor` is unset
    pub fn new(tee: &TeeSection, attestation: &Attestation) -> Result<Option<Self>> {
        let quote = hex::decode(attestation.quote.strip_prefix("0x").unwrap_or(&attestation.quote))
            .context("decoding the quote")?;
        if attestation.provider != SNP_PROVIDER {
            return Ok(None);
        }
        SnpReport::parse(&quote).context("the sev_guest quote is not a supported SEV-SNP report")?;
        let processor = tee.processor.clone().context("tee.processor is required with an SEV-SNP quote")?;
        Ok(Some(Self {
            quote,
            processor,
            cpu_models: tee.cpu_models.clone(),
            kds_base: tee.kds_base.clone(),
            refresh: tee.collateral_refresh,
            served: watch::channel(None).0,
        }))
    }

    /// The receiver the route reads.
    pub fn served(&self) -> Served {
        self.served.subscribe()
    }

    /// Refreshes the collateral forever. A failed refresh keeps the last copy and is retried; the
    /// loop ends only if the vendor client cannot be built.
    /// Error cases:
    /// - the HTTP client cannot be built
    pub async fn run(self) -> Result<()> {
        let started = Instant::now();
        let collateral = Collateral::new(&self.kds_base, &self.processor)?;
        // The held list's `nextUpdate` in Unix seconds, once a refresh has succeeded.
        let mut held: Option<Option<i64>> = None;
        let mut failures = 0u32;
        loop {
            let wait = match self.refresh_once(&collateral).await {
                Ok(fetched) => {
                    info!(
                        next_update = fetched.next_update,
                        bytes = fetched.json.len(),
                        "attestation collateral refreshed"
                    );
                    info!(alert_resolved = "collateral_stale", "attestation collateral is current");
                    if fetched.revoked {
                        error!(
                            alert = "collateral_revoked",
                            "the vendor revoked this node's attestation chain; verifiers now refuse the quote"
                        );
                    } else {
                        info!(alert_resolved = "collateral_revoked", "attestation chain is not revoked");
                    }
                    match &fetched.unlisted {
                        Some(reason) => error!(
                            alert = "cpu_model_unlisted",
                            "tee.cpu_models does not admit this node's own CPU model, so a peer running this \
                             configuration refuses its quote: {reason}"
                        ),
                        None => {
                            info!(alert_resolved = "cpu_model_unlisted", "tee.cpu_models admits this node's CPU model")
                        }
                    }
                    (held, failures) = (Some(fetched.next_update), 0);
                    self.served.send_replace(Some(fetched.json));
                    next_wait(self.refresh, fetched.next_update, unix_now())
                }
                Err(err) => {
                    warn!("attestation collateral refresh failed: {err:#}");
                    if is_stale(held, started.elapsed(), self.refresh, unix_now()) {
                        warn!(
                            alert = "collateral_stale",
                            "attestation collateral is stale or missing and refreshing fails: {err:#}"
                        );
                    }
                    failures = failures.saturating_add(1);
                    retry_wait(self.refresh, failures)
                }
            };
            sleep(wait).await;
        }
    }

    /// One bounded fetch and check of the collateral for this node's quote.
    /// Error cases:
    /// - the refresh exceeds its deadline, or the fetched collateral fails its checks other than an
    ///   authentic revocation of the intermediate, which is returned with `revoked` set
    pub(super) async fn refresh_once(&self, collateral: &Collateral<'_>) -> Result<Refreshed> {
        let report = SnpReport::parse(&self.quote)?;
        let fetched = timeout(REFRESH_DEADLINE, collateral.relayed(&report))
            .await
            .context("the refresh exceeded its deadline")??;
        let now = x509_parser::time::ASN1Time::from_timestamp(unix_now()).context("the host clock is out of range")?;
        let revoked = match fetched.check(&report, &self.processor, now) {
            Ok(()) => false,
            Err(err) if RelayedCollateral::is_revoked(&err) => true,
            Err(err) => return Err(err.context("the fetched collateral is not valid for this node's quote")),
        };
        let unlisted = fetched.check_cpu_model(&report, &self.cpu_models, now).err().map(|err| format!("{err:#}"));
        Ok(Refreshed {
            json: Bytes::from(fetched.to_json()),
            next_update: fetched.crl_next_update()?,
            revoked,
            unlisted,
        })
    }
}

/// Whether failing to refresh now deserves a page: the held list is within a day of its
/// `nextUpdate`, or nothing has been fetched for a refresh interval (at most 30 minutes) since
/// start. It is checked when a refresh fails, so the page lands on the first failure past that mark.
pub(super) fn is_stale(held: Option<Option<i64>>, uptime: Duration, refresh: Duration, now_secs: i64) -> bool {
    match held {
        Some(next_update) => next_update.is_some_and(|next| next - now_secs <= STALE_WINDOW_SECS),
        None => uptime >= refresh.min(FIRST_FETCH_PAGE_AFTER),
    }
}

/// How long to wait after a good refresh: the configured cadence, or half the time left to the
/// list's `nextUpdate` when that is sooner (never under five minutes, however close), so a
/// replacement list is fetched before the served one expires.
pub(super) fn next_wait(refresh: Duration, next_update: Option<i64>, now_secs: i64) -> Duration {
    let Some(next) = next_update else { return refresh };
    let half_left = Duration::from_secs(((next - now_secs) / 2).max(0) as u64);
    refresh.min(half_left.max(SHORT_WAIT.min(refresh)))
}

/// How long to wait after the `failures`th failed refresh in a row: `FIRST_RETRY`, doubling with each
/// failure after it up to `SHORT_WAIT`, and never past the configured cadence, `refresh`.
pub(super) fn retry_wait(refresh: Duration, failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    FIRST_RETRY.saturating_mul(1 << doublings).min(SHORT_WAIT).min(refresh)
}

/// The host's clock in Unix seconds, for dates only: a skew makes the node refuse or page, never accept.
fn unix_now() -> i64 {
    (crate::clock::now_ms() / 1000) as i64
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn a_failed_refresh_is_tried_again_from_seconds_doubling_to_five_minutes() {
        let daily = Duration::from_secs(24 * 3600);
        let waits: Vec<u64> = (1..=8).map(|failures| retry_wait(daily, failures).as_secs()).collect();
        assert_eq!(waits, [5, 10, 20, 40, 80, 160, 300, 300]);
        assert_eq!(retry_wait(daily, u32::MAX), SHORT_WAIT, "however many in a row");
        assert_eq!(retry_wait(Duration::from_secs(20), 4), Duration::from_secs(20), "never past the cadence");
    }
}
