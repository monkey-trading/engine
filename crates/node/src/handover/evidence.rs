//! A handover peer's evidence: a quote over the report data the step binds, with the vendor chain
//! that verifies it, or, between mock enclaves, a mock quote and a claimed stand-in measurement. A
//! hardware peer's CPU model must be one the verifying side lists (`tee.cpu_models`, or a release
//! manifest's), at that model's own minimum TCB: the vendor numbers TCB values per model, so a
//! peer is never held to the verifier's own platform numbers.

use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use engine_verify::{CpuModel, RelayedCollateral, SnpReport, Tcb, verify_quote};
use serde::{Deserialize, Serialize};

use crate::config::{TeeProvider, TeeSection};
use crate::tee::sealing::Platform;
use crate::tee::{Attestor, MOCK_QUOTE_MARKER};
use crate::verify::Collateral;

/// How long collateral `prefetch` fetched is reused: across a member's attempts to take its turn, a
/// fetch a minute while a holder stays unreachable.
pub(crate) const PREFETCH_REUSE: Duration = Duration::from_secs(60);

/// A quote, and what verifies it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Evidence {
    /// The attestor's provider name.
    provider: String,
    /// The quote, hex.
    quote: String,
    /// The vendor collateral for a hardware quote, as `/v1/attestation/collateral` serves it.
    #[serde(default)]
    collateral: Option<String>,
    /// The mock TEE's stand-in measurement, hex: a claim nothing proves.
    #[serde(default)]
    mock_launch_digest: Option<String>,
}

/// What verified evidence shows about the peer's release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Peer {
    pub launch_digest: [u8; 48],
    pub policy: u64,
}

/// Where this enclave's quotes come from, and their collateral.
pub(crate) struct Quoting<'a> {
    pub provider: TeeProvider,
    /// The vendor's processor name and key-distribution service, for hardware collateral.
    pub processor: Option<&'a str>,
    pub kds_base: &'a str,
}

impl<'a> From<&'a TeeSection> for Quoting<'a> {
    /// The quoting `[tee]` configures.
    fn from(tee: &'a TeeSection) -> Self {
        Self { provider: tee.provider, processor: tee.processor.as_deref(), kds_base: &tee.kds_base }
    }
}

impl Evidence {
    /// The evidence a node's `/v1/attestation` serves: its provider and quote, hex, and, for a hardware
    /// quote, the collateral its `/v1/attestation/collateral` serves.
    pub(crate) fn served(provider: String, quote: String, collateral: Option<String>) -> Self {
        Self { provider, quote, collateral, mock_launch_digest: None }
    }

    /// The Unix seconds at which the collateral's revocation list lapses, past which a verifier refuses the
    /// quote: `None` for a mock quote, which carries none, or a list that names no `nextUpdate`.
    /// Error cases:
    /// - the collateral or its revocation list does not parse
    pub(crate) fn lapses_at(&self) -> anyhow::Result<Option<i64>> {
        let Some(collateral) = &self.collateral else { return Ok(None) };
        RelayedCollateral::from_json(collateral.as_bytes())?.crl_next_update()
    }
}

/// The collateral fetched for one chip and TCB, kept for a while so each answer to a question does not
/// fetch it again from the vendor.
pub(crate) struct CollateralCache {
    reuse: Duration,
    held: tokio::sync::Mutex<Option<Held>>,
}

struct Held {
    chip: [u8; 64],
    tcb: Tcb,
    at: Instant,
    json: String,
}

impl CollateralCache {
    /// A cache that reuses a fetch for `reuse`.
    pub(crate) fn new(reuse: Duration) -> Self {
        Self { reuse, held: tokio::sync::Mutex::new(None) }
    }

    /// The collateral for `chip` at `tcb`: the one fetched within the reuse time, else `fetch`'s.
    /// Error cases:
    /// - `fetch` fails
    pub(super) async fn json<F: Future<Output = anyhow::Result<String>>>(
        &self,
        chip: [u8; 64],
        tcb: Tcb,
        fetch: impl FnOnce() -> F,
    ) -> anyhow::Result<String> {
        let mut held = self.held.lock().await;
        if let Some(kept) =
            held.as_ref().filter(|kept| kept.chip == chip && kept.tcb == tcb && kept.at.elapsed() < self.reuse)
        {
            return Ok(kept.json.clone());
        }
        let json = fetch().await?;
        *held = Some(Held { chip, tcb, at: Instant::now(), json: json.clone() });
        Ok(json)
    }

    /// A cache holding what this one holds, for as long as it lives: one exchange's quotes then read the
    /// collateral fetched before it began, however old that grows meanwhile.
    async fn pinned(&self) -> Self {
        let held = self.held.lock().await;
        let kept = held.as_ref().map(|kept| Held { json: kept.json.clone(), ..*kept });
        Self { reuse: Duration::MAX, held: tokio::sync::Mutex::new(kept) }
    }
}

/// Fills `cache` with this enclave's quote collateral, by one quote over no data, unless it holds a fresh
/// fetch, and returns it pinned for one exchange: a step that must answer a challenge within a deadline
/// fetches first, and its quote over the challenge reads the pinned copy, fetching nothing after it.
/// Error cases:
/// - see `produce`
pub(crate) async fn prefetch(
    quoting: &Quoting<'_>,
    attestor: &dyn Attestor,
    platform: &Platform,
    cache: &CollateralCache,
) -> anyhow::Result<CollateralCache> {
    produce_with(quoting, attestor, platform, [0; 64], Some(cache)).await?;
    Ok(cache.pinned().await)
}

/// This enclave's evidence over `report_data`, fetching the vendor chain for a hardware quote.
/// Error cases:
/// - the attestor cannot quote, or a hardware quote is not an SEV-SNP report, `tee.processor` is
///   unset, or its collateral cannot be fetched
pub(crate) async fn produce(
    quoting: &Quoting<'_>,
    attestor: &dyn Attestor,
    platform: &Platform,
    report_data: [u8; 64],
) -> anyhow::Result<Evidence> {
    produce_with(quoting, attestor, platform, report_data, None).await
}

/// `produce`, taking a hardware quote's collateral from `cache` while it holds that chip's and TCB's.
/// Error cases:
/// - see `produce`
pub(crate) async fn produce_with(
    quoting: &Quoting<'_>,
    attestor: &dyn Attestor,
    platform: &Platform,
    report_data: [u8; 64],
    cache: Option<&CollateralCache>,
) -> anyhow::Result<Evidence> {
    let (provider, quote) = attestor.attest(report_data)?;
    let (collateral, mock_launch_digest) = match quoting.provider {
        TeeProvider::Mock => (None, Some(hex::encode(platform.launch_digest))),
        TeeProvider::ConfigfsTsm => {
            let report = SnpReport::parse(&quote).context("a handover needs an SEV-SNP quote")?;
            let processor = quoting.processor.context("tee.processor is required to fetch the quote's collateral")?;
            let fetch = || async {
                let collateral = Collateral::new(quoting.kds_base, processor)?.relayed(&report).await?;
                String::from_utf8(collateral.to_json()).context("collateral is JSON")
            };
            let json = match cache {
                Some(cache) => cache.json(report.chip_id, report.reported_tcb, fetch).await?,
                None => fetch().await?,
            };
            (Some(json), None)
        }
    };
    Ok(Evidence { provider, quote: hex::encode(quote), collateral, mock_launch_digest })
}

/// What `evidence` shows, once it binds `report_data`. A real enclave takes a hardware quote whose
/// chain verifies to the vendor roots, plus `root_pem` in tests, unrevoked at `now_seconds`, from a
/// chip of one of `cpu_models` at no less than that model's minimum TCB; a mock enclave takes only a
/// mock quote.
/// Error cases:
/// - the evidence is the other kind than `own` takes, or does not bind `report_data`
/// - a hardware quote does not verify (see `engine_verify::verify_quote`), its chip is not one of
///   `cpu_models` at that model's minimum, or it has no time to check its chain at; a mock claim is
///   not a 48-byte measurement
pub(crate) fn verify(
    own: TeeProvider,
    cpu_models: &[CpuModel],
    evidence: &Evidence,
    report_data: &[u8; 64],
    now_seconds: Option<i64>,
    root_pem: Option<&str>,
) -> anyhow::Result<Peer> {
    let quote = hex::decode(&evidence.quote).context("the peer's quote is not hex")?;
    match own {
        TeeProvider::Mock => {
            ensure!(evidence.provider == "mock", "a mock enclave hands over to mock enclaves only");
            ensure!(quote == [MOCK_QUOTE_MARKER, &report_data[..]].concat(), "the peer's mock quote binds other data");
            let digest = evidence.mock_launch_digest.as_deref().context("the mock peer names no measurement")?;
            let launch_digest = hex::decode(digest)
                .ok()
                .and_then(|digest| digest.try_into().ok())
                .context("the mock peer's measurement is not 48 bytes of hex")?;
            Ok(Peer { launch_digest, policy: 0 })
        }
        TeeProvider::ConfigfsTsm => {
            ensure!(evidence.provider != "mock", "a real enclave never hands over to a mock one");
            let collateral = evidence.collateral.as_deref().context("the peer's quote comes without collateral")?;
            let collateral = RelayedCollateral::from_json(collateral.as_bytes())?;
            let now = now_seconds.context("no trusted time to check the peer's certificates at")?;
            let verified = verify_quote(&quote, &collateral, root_pem, now, cpu_models)?;
            ensure!(verified.report_data == *report_data, "the peer's quote binds other data");
            Ok(Peer { launch_digest: verified.measurement, policy: verified.policy })
        }
    }
}

/// Requires a peer, a successor, a vouched standby or a member verifying the log, to run under the
/// same guest policy as this release, since the launch measurement does not cover the policy and one
/// that allowed debugging would expose what it is given. Its TCB is checked against its own CPU
/// model's minimum when its evidence verifies (`verify`), never against this platform's.
/// Error cases:
/// - the policy differs
pub(crate) fn same_policy(own: &Platform, peer: &Peer) -> anyhow::Result<()> {
    ensure!(
        peer.policy == own.policy,
        "the peer's guest policy {:#x} differs from this release's {:#x}",
        peer.policy,
        own.policy
    );
    Ok(())
}
