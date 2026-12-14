//! The followed operator's ML-DSA-65 key, under which its stream's chain points must verify
//! (`engine_wire::frames`). A follower fixes the key before it reads a frame, from its own configuration
//! or its own checks, never from the stream, so a stream that drops its points fails at the deadline
//! rather than reading as classical:
//! - a `--standby` node, which runs no enclave, takes the key whose id `[standby].pq_key_id` names, from
//!   the same verified attestation as `[standby].enclave`; each stint takes the key the operator's
//!   `/v1/attestation` serves and holds it to that id. A standby of the alpha deployment, whose
//!   releases attest no ML-DSA key, follows by ECDSA alone, only as `[standby].alpha_classical` says;
//! - a rotation-set member takes the key the operator's attestation binds once its own enclave's checks
//!   pass: the quote binds the bundle, under the member's provider, `[[tee.cpu_models]]` and guest
//!   policy, as a handover's evidence does (`handover::evidence`); the bundle names the followed enclave,
//!   the vault's signer; and the release the quote proves belongs (`releaseOwner`) to the candidate the
//!   registry names, or belongs to a candidate and signed the newest head, as the key holder a member
//!   follows while a down successor's turn waits for its skip, read at the latest block a strict majority
//!   of the custody providers agrees on (`holds_keys`). A mock quote proves no release, so between mock
//!   enclaves only the first two hold. A member holds the key for the vault's signer and signer epoch it
//!   was checked under, which it reads at every stint, since the signer's keys move together at a
//!   handover; it holds it across its followers and its own turns (`HeldKeys`). A new origin, as at each
//!   turn, that presents the same key under the same signer and epoch is followed at once and its quote
//!   checked in the background, so a turn change waits on no vendor collateral; a new epoch, as a
//!   promotion or a `setSigner` that installs the same address again makes, or another key is checked in
//!   full before anything is followed.
//!
//! Once the vault records each signer epoch's PQ key id, a member can read the key's id there instead.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use alloy::primitives::{Address, B256};
use anyhow::{Context, bail, ensure};
use engine_core::types::AccountId;
use engine_verify::{Attestation, AttestationBundle};
use engine_wire::{PqPublicKey, Signer};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::config::{NodeConfig, TeeProvider};
use crate::custody::StandbyReader;
use crate::handover::assigned::call;
use crate::handover::evidence::{self, Evidence, same_policy};
use crate::handover::quorum::namedOperatorCall;
use crate::liveness::chain::LivenessDomain;
use crate::liveness::operator::PeerChecks;
use crate::liveness::unowned::head_release;
use crate::standby::deployment::Deployed;
use crate::standby::{Followed, node_client};
use crate::standby_key::chain::{StandbyChain, StandbyDomain, release_owner, signerEpochCall};
use crate::tee::MOCK_QUOTE_MARKER;
use crate::tee::sealing::Release;

/// How long a read of the operator's attestation or its collateral may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
/// The most bytes an attestation or its collateral may carry.
const MAX_BYTES: usize = 1024 * 1024;

/// Where a follower takes the followed operator's ML-DSA key from.
pub(crate) struct OperatorKeys {
    source: Source,
}

/// Where the key comes from.
enum Source {
    /// The key whose id `[standby].pq_key_id` names.
    Named(B256),
    /// None: `[standby].alpha_classical`, the alpha deployment's ECDSA alone.
    Classical,
    /// The key an attestation binds once this enclave's own checks, on this platform, pass.
    Attested(Box<Attested>),
    /// A key a test fixes, taken after a delay a test sets.
    #[cfg(test)]
    Fixed(PqPublicKey, Duration),
}

/// A rotation-set member's key source.
struct Attested {
    checks: Arc<PeerChecks>,
    /// The chain its checks read, connected at the first.
    chain: Option<Arc<ChainRead>>,
    keys: HeldKeys,
}

/// The key a member holds, shared by every key source it opens, so it outlives each follower and the
/// member's own turns: after its turn it follows its successor, who holds the keys it handed over, under
/// the key it held before.
pub(crate) type HeldKeys = Arc<Mutex<Keys>>;

/// What a member's key sources share.
#[derive(Default)]
pub(crate) struct Keys {
    held: Option<Held>,
    /// The background check of a new origin's quote that presented the held key: the origin and the
    /// task.
    recheck: Option<(String, JoinHandle<anyhow::Result<PqPublicKey>>)>,
    /// The origin whose background check last failed, whose `operator_quote_unverified` episode is open.
    unverified: Option<String>,
}

/// The key a member took, for the vault's signer and signer epoch it was checked under, and the origin
/// whose quote was checked in full. The signer's keys, the ML-DSA key among them, move together at a
/// handover, so another origin that presents the same key under the same signer and epoch holds them.
#[derive(Clone)]
struct Held {
    enclave: AccountId,
    epoch: u64,
    key: PqPublicKey,
    origin: String,
}

/// What a member's checks read through the custody quorum: the reader, and the vault's chain id, the
/// vault and its log heads contract.
struct ChainRead {
    reader: StandbyReader,
    at: (u64, Address, Address),
}

/// A full check of an operator's quote, for the background or before a key is held.
type Check = Box<dyn Fn(Followed) -> BoxFuture<'static, anyhow::Result<PqPublicKey>> + Send + Sync>;

impl OperatorKeys {
    /// The key whose id `[standby].pq_key_id` names: a `--standby` node's.
    pub(crate) fn named(id: B256) -> Self {
        Self { source: Source::Named(id) }
    }

    /// No key: frames verify by ECDSA alone, for a standby of the alpha deployment only
    /// (`[standby].alpha_classical`).
    pub(crate) fn classical() -> Self {
        Self { source: Source::Classical }
    }

    /// The key an attestation binds once `checks`, this enclave's provider, CPU models and platform,
    /// pass, held in `keys`, which the member's other key sources share: a rotation-set member's.
    pub(crate) fn attested(checks: PeerChecks, keys: HeldKeys) -> Self {
        Self { source: Source::Attested(Box::new(Attested { checks: Arc::new(checks), chain: None, keys })) }
    }

    /// The key an attestation binds once a mock enclave's checks pass: a mock member's, as the rotation
    /// scenarios run them.
    #[cfg(test)]
    pub(crate) fn mock_attested() -> Self {
        let platform = crate::tee::sealing::Platform { launch_digest: [0; 48], policy: 0, tcb: 0 };
        Self::attested((TeeProvider::Mock, Vec::new(), platform), HeldKeys::default())
    }

    /// `key`, whatever the operator serves: for tests whose subject is not the key's source.
    #[cfg(test)]
    pub(crate) fn fixed(key: PqPublicKey) -> Self {
        Self::fixed_after(key, Duration::ZERO)
    }

    /// `fixed`, each take of the key waiting `delay` first, as a slow read of an attestation does.
    #[cfg(test)]
    pub(crate) fn fixed_after(key: PqPublicKey, delay: Duration) -> Self {
        Self { source: Source::Fixed(key, delay) }
    }

    /// The identity `followed`'s frames must be signed by: its enclave and the ML-DSA key this source
    /// takes for it.
    /// Error cases:
    /// - the operator's attestation cannot be read or parsed, or serves no ML-DSA key
    /// - by name: the served key's id is not `[standby].pq_key_id`, or the bundle does not bind it to the
    ///   followed enclave
    /// - by attestation: the chain cannot be read, or a check fails (see `Attested::key`)
    pub(crate) async fn signer(&mut self, cfg: &impl Deployed, followed: &Followed) -> anyhow::Result<Signer> {
        let key = match &mut self.source {
            Source::Classical => return Ok(Signer::classical_only(followed.enclave.0)),
            Source::Named(id) => named_key(followed, *id).await?,
            Source::Attested(attested) => {
                let node = cfg.node().context("a key read through the chain needs the node's own config")?;
                attested.key(node, followed).await?
            }
            #[cfg(test)]
            Source::Fixed(key, delay) => {
                tokio::time::sleep(*delay).await;
                key.clone()
            }
        };
        Ok(Signer::hybrid(followed.enclave.0, key))
    }
}

impl Attested {
    /// The key `followed`'s attestation binds (see `take`), its quote checked on this platform, `checks`,
    /// and on hardware with its release one that may hold the keys, read through the custody quorum
    /// (`holds_keys`). A mock quote needs no vendor collateral, so a mock member checks each new origin
    /// in full first.
    /// Error cases:
    /// - on hardware, the node has no `[log_heads]`, or the vault's signer epoch cannot be read
    /// - see `take` and `checked_key`
    async fn key(&mut self, cfg: &NodeConfig, followed: &Followed) -> anyhow::Result<PqPublicKey> {
        let checks = self.checks.clone();
        if checks.0 == TeeProvider::Mock {
            let held = self.lock().held.clone().filter(|held| held.enclave == followed.enclave);
            if let Some(held) = held.filter(|held| held.origin == followed.origin) {
                return Ok(held.key);
            }
            let key = checked_key(&checks, followed, (crate::clock::now_ms() / 1000, None), async |_| Ok(())).await?;
            let (enclave, origin) = (followed.enclave, followed.origin.clone());
            self.lock().held = Some(Held { enclave, epoch: 0, key: key.clone(), origin });
            return Ok(key);
        }
        let chain = match &self.chain {
            Some(chain) => chain.clone(),
            None => self.chain.insert(Arc::new(ChainRead::connect(cfg)?)).clone(),
        };
        let epoch = chain.clone().signer_epoch();
        let check: Check = Box::new(move |followed| {
            let (chain, checks) = (chain.clone(), checks.clone());
            Box::pin(async move { attested_key(&chain, &checks, &followed).await })
        });
        self.take(followed, epoch, check).await
    }

    /// The key for `followed`, once the vault's signer epoch, `epoch`, is read: the held one when the
    /// vault's signer and that epoch are the ones it was checked under, at once at the origin it was
    /// checked at, and at another origin once it presents the key, the origin's quote then checked in the
    /// background by `check`, which pages Warning `operator_quote_unverified` when it fails; otherwise the
    /// key `check` takes in full, before anything is followed, as after a promotion's new epoch or a
    /// `setSigner` that installs the same address again.
    /// Error cases:
    /// - `epoch` fails, the attestation cannot be read, or `check` fails
    async fn take(
        &mut self,
        followed: &Followed,
        epoch: impl Future<Output = anyhow::Result<u64>>,
        check: Check,
    ) -> anyhow::Result<PqPublicKey> {
        let held = {
            let mut keys = self.lock();
            keys.collect();
            // A check of an origin the operator has left would page for nothing.
            if let Some((_, left)) = keys.recheck.take_if(|(origin, _)| *origin != followed.origin) {
                left.abort();
            }
            keys.leave(&followed.origin);
            keys.held.clone()
        };
        let epoch = epoch.await.context("reading the vault's signer epoch")?;
        if let Some(held) = held.filter(|held| (held.enclave, held.epoch) == (followed.enclave, epoch)) {
            if held.origin == followed.origin {
                return Ok(held.key);
            }
            let (_, bundle) = served(followed).await?;
            if bundle.pq_public_key.as_ref() == Some(&held.key) {
                let mut keys = self.lock();
                if keys.recheck.is_none() {
                    let checked = rechecked(followed.origin.clone(), held.key.clone(), check(followed.clone()));
                    keys.recheck = Some((followed.origin.clone(), tokio::spawn(checked)));
                }
                return Ok(held.key);
            }
        }
        let key = check(followed.clone()).await?;
        let (enclave, origin) = (followed.enclave, followed.origin.clone());
        self.lock().held = Some(Held { enclave, epoch, key: key.clone(), origin });
        Ok(key)
    }

    /// The key sources' shared state.
    fn lock(&self) -> std::sync::MutexGuard<'_, Keys> {
        self.keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Keys {
    /// Takes the background check's outcome once it is done: one that took the held key makes its
    /// origin the held key's, which later stints then follow with no fetch; one that failed leaves its
    /// episode open (`unverified`).
    fn collect(&mut self) {
        let Some((origin, task)) = self.recheck.take_if(|(_, task)| task.is_finished()) else { return };
        match (task.now_or_never(), self.held.as_mut()) {
            (Some(Ok(Ok(key))), Some(held)) if held.key == key => {
                held.origin = origin;
                self.unverified = None;
            }
            (Some(Ok(Err(_))), _) => self.unverified = Some(origin),
            _ => {}
        }
    }

    /// Resolves the open `operator_quote_unverified` episode of an origin the operator has left for
    /// `origin`, which no check of this member's reads again.
    fn leave(&mut self, origin: &str) {
        if let Some(left) = self.unverified.take_if(|left| left != origin) {
            info!(
                alert_resolved = "operator_quote_unverified",
                origin = left,
                "the operator left this origin, so its quote is no longer followed"
            );
        }
    }
}

impl ChainRead {
    /// The chain `cfg`'s custody quorum reads.
    /// Error cases:
    /// - the node has no `[log_heads]` or `[custody.evm]`, or the vault does not parse
    fn connect(cfg: &NodeConfig) -> anyhow::Result<Self> {
        let log_heads = cfg.log_heads.as_ref().context("a member's checks read the chain through [log_heads]")?;
        let reader = StandbyReader::connect_named(&cfg.custody, log_heads.contract, "operator_key")?;
        let vault: Address = cfg.custody.vault.parse().context("custody.vault")?;
        Ok(Self { reader, at: (cfg.custody.chain_id, vault, log_heads.contract) })
    }

    /// The vault's signer epoch (see `signer_epoch`).
    /// Error cases:
    /// - see `signer_epoch`
    async fn signer_epoch(self: Arc<Self>) -> anyhow::Result<u64> {
        signer_epoch(&self.reader, self.at.1).await
    }
}

/// The signer epoch of `vault` at the latest block of `chain` a strict majority of the providers agrees
/// on: a member's read at every stint.
/// Error cases:
/// - the providers have no quorum, or the read fails
pub(crate) async fn signer_epoch(chain: &impl StandbyChain, vault: Address) -> anyhow::Result<u64> {
    let block = chain.latest().await?;
    call(&block, "operator_key_epoch", vault, signerEpochCall {}).await
}

/// `check`, the background check of `origin`'s quote, which must take `key`; pages Warning
/// `operator_quote_unverified` when it does not, and resolves it when it does.
async fn rechecked(
    origin: String,
    key: PqPublicKey,
    check: BoxFuture<'static, anyhow::Result<PqPublicKey>>,
) -> anyhow::Result<PqPublicKey> {
    let checked = check.await.and_then(|taken| {
        ensure!(taken == key, "it binds another ML-DSA key than the one its signer epoch proved");
        Ok(taken)
    });
    match &checked {
        Ok(_) => {
            info!(alert_resolved = "operator_quote_unverified", origin, "the operator's quote at its origin checks")
        }
        Err(e) => warn!(
            alert = "operator_quote_unverified",
            origin,
            "following the operator under the ML-DSA key its signer epoch proved, but its quote at this origin \
             does not check: {e:#}"
        ),
    }
    checked
}

/// The key `followed`'s attestation serves, once its id is `id` and the bundle binds it to the followed
/// enclave.
/// Error cases:
/// - see `OperatorKeys::signer`
async fn named_key(followed: &Followed, id: B256) -> anyhow::Result<PqPublicKey> {
    let (_, bundle) = served(followed).await?;
    let key = bundle.pq_public_key.context("the operator's attestation binds no ML-DSA key")?;
    ensure!(
        key.key_id() == id.0,
        "the operator serves ML-DSA key 0x{}, not [standby].pq_key_id {id}: pin the id from the operator's verified \
         attestation",
        hex::encode(key.key_id())
    );
    Ok(key)
}

/// The key `followed`'s attestation binds, once this enclave's checks on its platform, `checks`, pass
/// (`checked_key`), at the host's time, which the registry naming the release bounds, and with the
/// release one that may hold the keys, read through `chain` (`holds_keys`).
/// Error cases:
/// - see `checked_key`
/// - the chain cannot be read, or the release the quote proves may not hold the keys (see `holds_keys`)
async fn attested_key(chain: &ChainRead, checks: &PeerChecks, followed: &Followed) -> anyhow::Result<PqPublicKey> {
    let approve = async |release: Release| holds_keys(&chain.reader, chain.at, &release).await;
    checked_key(checks, followed, (crate::clock::now_ms() / 1000, None), approve).await
}

/// The key `followed`'s attestation binds, once `checks`, this enclave's provider, CPU models and
/// platform, pass: the quote binds the bundle under that provider and those models, its chain to the
/// vendor roots, and `root_pem` in tests, valid at `now_secs`, and runs under the platform's guest
/// policy, and on hardware `approve` takes the release it proves. A mock quote proves no release.
/// Error cases:
/// - the attestation or its collateral cannot be read, or the bundle names another enclave or binds no
///   ML-DSA key
/// - the quote is another provider's, does not verify, or binds another bundle (see `evidence::verify`),
///   or runs under another guest policy
/// - `approve` refuses the release
async fn checked_key(
    checks: &PeerChecks,
    followed: &Followed,
    (now_secs, root_pem): (i64, Option<&str>),
    approve: impl AsyncFnOnce(Release) -> anyhow::Result<()>,
) -> anyhow::Result<PqPublicKey> {
    let (attestation, bundle) = served(followed).await?;
    // `/v1/attestation` writes the quote as `0x` hex, and a handover's evidence carries it bare.
    let quote_hex = attestation.quote.trim_start_matches("0x");
    let quote = hex::decode(quote_hex).context("the attestation's quote")?;
    let (provider, cpu_models, platform) = checks;
    let report_data = bundle.report_data();
    match provider {
        // A mock quote proves no measurement, so there is no release to check.
        TeeProvider::Mock => ensure!(
            attestation.provider == "mock" && quote == [MOCK_QUOTE_MARKER, &report_data[..]].concat(),
            "the operator's mock quote binds another bundle"
        ),
        TeeProvider::ConfigfsTsm => {
            let collateral = fetch(followed, "/v1/attestation/collateral").await?;
            let collateral = String::from_utf8(collateral).context("the operator's collateral is not text")?;
            let evidence = Evidence::served(attestation.provider.clone(), quote_hex.to_owned(), Some(collateral));
            let peer = evidence::verify(*provider, cpu_models, &evidence, &report_data, Some(now_secs), root_pem)?;
            same_policy(platform, &peer)?;
            approve(Release { launch_digest: peer.launch_digest, config_sha256: bundle.config_sha256 }).await?;
        }
    }
    bundle.pq_public_key.context("the operator's attestation binds no ML-DSA key")
}

/// Requires `release` to be one that may hold the keys, at the latest block of `chain` a strict majority of
/// the custody providers agrees on, for the vault `vault` on `chain_id` and its `log_heads`: a release that
/// belongs (`releaseOwner`) to the candidate the registry names, or one that belongs to a candidate and
/// signed the signer epoch's newest head, as the key holder a member follows while a down successor's turn
/// waits for its skip. The second branch rests on a head that `LogHeads` took only under the vault's current
/// signer key, which a host without that key cannot forge, so it admits only the release that holds the keys.
/// Only the registry's timelock, by approving or installing a release, or its deployment makes a release
/// belong to a candidate, and it belongs for good, so a release the named candidate has moved off still
/// passes. That is safe because the bundle must also name the vault's signer: a release's code binds only
/// its own keys, so only an enclave that holds the signer's keys can produce one, and a superseded release
/// holds them only until its handover ends.
/// Error cases:
/// - the providers have no quorum, or a read fails
/// - the release belongs to no candidate, or to another than the registry names and signed no newest head
async fn holds_keys(
    chain: &impl StandbyChain,
    (chain_id, vault, log_heads): (u64, Address, Address),
    release: &Release,
) -> anyhow::Result<()> {
    let block = chain.latest().await?;
    let domain = StandbyDomain::at(&block, chain_id, vault).await?;
    let id = B256::from(release.id());
    let owner = release_owner(&block, &domain, id).await?;
    let Some(owner) = owner else {
        bail!("the operator's quote proves release {id}, which the registry's timelock never approved or installed")
    };
    let named = call(&block, "operator_key_named", domain.registry, namedOperatorCall {}).await?;
    if owner.0 == named.candidate.0.0 {
        return Ok(());
    }
    let epoch = call(&block, "operator_key_epoch", vault, signerEpochCall {}).await?;
    let newest = head_release(&block, &LivenessDomain { standby: domain, log_heads }, epoch).await?;
    ensure!(
        newest == id,
        "the operator's quote proves release {id}, which belongs to candidate {owner}, not the candidate the \
         registry names, and signed no newest head"
    );
    Ok(())
}

/// The attestation `followed` serves, and its bundle, which must name the followed enclave.
/// Error cases:
/// - the read fails or is over `MAX_BYTES`, the attestation does not parse, its bundle does not decode
///   with the key it serves, or names another enclave
async fn served(followed: &Followed) -> anyhow::Result<(Attestation, AttestationBundle)> {
    let body = fetch(followed, "/v1/attestation").await?;
    let attestation: Attestation =
        serde_json::from_slice(&body).context("the operator's attestation does not parse")?;
    let key = attestation.pq_public_key.as_deref().map(PqPublicKey::from_base64).transpose();
    let key = key.context("the operator's attestation serves a malformed ML-DSA-65 key")?;
    let bundle = hex::decode(attestation.bundle.trim_start_matches("0x")).context("the attestation's bundle")?;
    let bundle = AttestationBundle::decode(&bundle, key).context("the operator's attestation bundle")?;
    ensure!(
        bundle.enclave_address == followed.enclave.0,
        "the operator's attestation names the enclave 0x{}, not the followed {}",
        hex::encode(bundle.enclave_address),
        followed.enclave
    );
    Ok((attestation, bundle))
}

/// The body `followed` serves at `path`.
/// Error cases:
/// - the request fails, times out, answers other than 200, or carries more than `MAX_BYTES`
async fn fetch(followed: &Followed, path: &str) -> anyhow::Result<Vec<u8>> {
    let client = node_client(followed.danger_accept_invalid_certs, FETCH_TIMEOUT)?;
    let url = format!("{}{path}", followed.origin.trim_end_matches('/'));
    let mut response = client.get(&url).send().await.with_context(|| format!("reading {url}"))?;
    ensure!(response.status().is_success(), "{url} answered {}", response.status());
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.with_context(|| format!("reading {url}"))? {
        ensure!(body.len() + chunk.len() <= MAX_BYTES, "{url} answered more than {MAX_BYTES} bytes");
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

mod held;
#[cfg(test)]
pub(crate) use held::held_for_test;
pub(crate) use held::{held_expect, held_key, restore, sealable, signer_and_epoch};

#[cfg(test)]
mod tests;
