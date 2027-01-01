//! This module is the cloud backend, which starts a Compute Engine instance from the release's prover image for each
//! proof. The side keeps no proving hardware running for a dispute that may never come.
//!
//! For each step, the backend uploads the guest's input to the bucket, under a prefix named by the statement's hash.
//! It then starts an instance in the first placement that the cloud does not reject and whose prover starts within the
//! boot timeout. The instance's startup script (`startup.sh`) proves the input with the prover image and cuts the proof
//! into its parts. It writes its start marker, its parts, its log and its status under a prefix of its own, named by
//! the instance. Once its parts are all uploaded, it writes its name to the proof's `done` object. The backend deletes
//! the instance once it reads the status, reads the parts back into its work directory, and checks that they state the
//! step's statement. A proof that fails on one placement tries the other placements first next time. A proof that an
//! earlier instance finished, which `done` names, is read back from the bucket with no new instance.
//!
//! Three things limit an instance's life:
//! - The backend deletes the instance once the proof ends, fails or runs past its limit, and when the task that proves
//!   it is dropped.
//! - Every five minutes, and once when the side starts, the backend deletes each instance with the side's prefix that
//!   no proof of this run owns. That covers an instance that a stopped run left, and one whose deletion failed.
//! - The cloud deletes every instance once it has run for `max_run`, whatever the side does. An instance whose script
//!   has ended keeps running until then, so that this limit still applies to it.
//!
//! A placement that the cloud rejects gives way to the next, under Warning `prover_fallback`. When every placement
//! fails, the backend pages Critical `prover_unplaced`, fails the proof, and the queue tries again a minute later. A
//! failed deletion pages Warning `prover_cleanup_failed` until a sweep deletes every instance that no proof owns. A key
//! that is delivered or named but cannot be used pages Warning `prover_key_unusable`.
//!
//! A proof's inputs are public, and the vault verifies the proof on chain. A cloud instance can therefore delay a
//! proof, but it cannot make a false one pass.

mod api;
mod auth;
mod instance;
mod readback;
#[cfg(test)]
pub(crate) mod stand_in;
mod sweep;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use alloy::primitives::{B256, keccak256};
use anyhow::{Context, anyhow, bail, ensure};
use base64::Engine;
use futures_util::future::BoxFuture;
use prometheus_client::metrics::gauge::Gauge;
use tracing::{Instrument, Span, error, info, warn};

pub(crate) use api::Endpoints;

use crate::config::{CloudCredentials, CloudProver, Placement, Values};
use crate::dispute::prove::Step;
use crate::dispute::prove::cloud::api::{Api, Inserted, InstanceState, MAX_OBJECT, TooLarge};
use crate::dispute::prove::cloud::auth::ServiceKey;
use crate::dispute::prove::cloud::instance::Running;
use crate::dispute::prove::cloud::readback::{Missing, read_parts};
use crate::dispute::prove::parts::Proof;
use crate::dispute::prove::queue::{Backend, Limit};

/// The instance's startup script.
const STARTUP_SCRIPT: &str = include_str!("startup.sh");
/// How often a proof's status is read while its instance proves. A test reads it more often.
const STATUS_POLL: Duration = if cfg!(test) { Duration::from_millis(200) } else { Duration::from_secs(15) };
/// How often an instance is read while its prover starts. A test reads it more often.
const BOOT_POLL: Duration = if cfg!(test) { Duration::from_millis(200) } else { Duration::from_secs(5) };
/// How many reads in a row may fail while an instance proves before the side gives the proof up. At one read each
/// `STATUS_POLL`, that is five minutes.
const READ_FAILURES: u32 = 20;
/// How many times the side tries an upload or a download before it gives up.
const ATTEMPTS: u32 = 4;
/// How long the side waits between two tries of an upload or a download. A test waits less.
const RETRY_WAIT: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(2) };
/// The most bytes of a failed proof's log that its error quotes.
const LOG_TAIL: usize = 2_048;
/// The most bytes of a status, a start marker or the `done` object.
const MAX_MARKER: usize = 256;
/// How often the side deletes the instances that no proof owns.
const SWEEP_INTERVAL: Duration = Duration::from_secs(300);

/// The cloud backend.
#[derive(Clone)]
pub(crate) struct Cloud {
    inner: Arc<Inner>,
}

/// What every proof of the cloud backend shares.
struct Inner {
    /// The client, or why there is none, as when the credentials were not delivered.
    api: Result<Api, String>,
    images: Vec<(B256, String)>,
    placements: Vec<Placement>,
    work_dir: PathBuf,
    prefix: String,
    instance_service_account: String,
    boot_timeout: Duration,
    max_run: Duration,
    disk_gb: u64,
    disk_type: String,
    boot_image: String,
    /// This run's own id, which each instance it starts carries in its `engine-prover-run` label.
    run: String,
    /// The instances that a live proof owns, by name. The sweep deletes every other instance with the side's prefix.
    owned: Mutex<BTreeSet<String>>,
    /// The zone of each instance that this run asked for and has not yet seen deleted, by name.
    asked: Mutex<BTreeMap<String, String>>,
    /// The placements, by index, on which each proof has failed, by the hash of the proof's statement.
    failed: Mutex<BTreeMap<B256, BTreeSet<usize>>>,
    /// Whether a deletion or a sweep has failed since the last sweep that deleted every instance it meant to.
    cleanup_failing: AtomicBool,
    /// The proofs, by the hash of their statement, for which a task waits for the limit to resolve their placement
    /// alerts.
    expiring: Mutex<BTreeSet<B256>>,
    /// The instances that this run asked for and has not seen deleted, which the node's metrics serve as
    /// `engine_prover_instances`.
    instances: Gauge,
}

/// Reads the service account key in the file at `path`. No message quotes the key.
/// Error cases:
/// - the file cannot be read, or holds no usable key (`ServiceKey::parse`)
fn key_from_file(path: &Path) -> Result<ServiceKey, String> {
    std::fs::read(path)
        .map_err(|e| format!("reading the service account key {}: {e}", path.display()))
        .and_then(|json| ServiceKey::parse(&json).map_err(|e| format!("{e:#}")))
}

/// Checks that the file at `path` holds a service account key that the backend can use, as `Cloud::new` reads it.
/// `engine watch --check` calls it. No message quotes the key.
/// Error cases:
/// - the file cannot be read, or holds no usable key
pub(crate) fn check_key_file(path: &Path) -> anyhow::Result<()> {
    key_from_file(path).map(|_| ()).map_err(anyhow::Error::msg)
}

impl Cloud {
    /// Returns the backend that `section` configures, calling `endpoints`. The service account key comes from the file
    /// the section names, or from the delivered secret it names in `secrets`. A backend whose key is missing proves
    /// nothing, and each proof fails naming why. A key that is there but cannot be used pages Warning
    /// `prover_key_unusable`, and a usable one resolves that alert. No message quotes the key.
    /// Error cases:
    /// - the HTTP client cannot be built
    pub(crate) fn new(
        section: &CloudProver,
        endpoints: Endpoints,
        secrets: Option<&Values>,
        instances: Gauge,
    ) -> anyhow::Result<Self> {
        // Each failure says whether it pages. A secret that no bundle delivered pages `secret_missing` instead.
        let key = match &section.credentials {
            CloudCredentials::File(path) => key_from_file(path).map_err(|why| (true, why)),
            CloudCredentials::Secret(name) => match secrets.and_then(|values| values.get(name)) {
                None => Err((
                    false,
                    format!("the delivered secret {name}, which holds the service account key, is missing"),
                )),
                Some(value) => base64::engine::general_purpose::STANDARD
                    .decode(value.expose())
                    .map_err(|_| format!("the delivered secret {name} is not base64"))
                    .and_then(|json| ServiceKey::parse(&json).map_err(|e| format!("{e:#}")))
                    .map_err(|why| (true, why)),
            },
        };
        let client = Api::client()?;
        let api = match key {
            Ok(key) => {
                info!(alert_resolved = "prover_key_unusable", "the cloud prover's service account key is usable");
                Ok(Api {
                    client,
                    endpoints,
                    key: Arc::new(key),
                    project: section.project.clone(),
                    bucket: section.bucket.clone(),
                })
            }
            Err((true, why)) => {
                warn!(alert = "prover_key_unusable", "the cloud prover proves nothing: {why}");
                Err(why)
            }
            Err((false, why)) => {
                warn!("the cloud prover proves nothing: {why}");
                Err(why)
            }
        };
        let images = section.images.iter().map(|image| (image.program, image.image.clone())).collect();
        let inner = Inner {
            api,
            images,
            placements: section.placements.clone(),
            work_dir: section.work_dir.clone(),
            prefix: section.name_prefix.clone(),
            instance_service_account: section.instance_service_account.clone(),
            boot_timeout: section.boot_timeout,
            max_run: section.max_run,
            disk_gb: section.disk_gb,
            disk_type: section.disk_type.clone(),
            boot_image: section.boot_image.clone(),
            run: format!("{:08x}", rand::random::<u32>()),
            owned: Mutex::new(BTreeSet::new()),
            asked: Mutex::new(BTreeMap::new()),
            failed: Mutex::new(BTreeMap::new()),
            cleanup_failing: AtomicBool::new(false),
            expiring: Mutex::new(BTreeSet::new()),
            instances,
        };
        Ok(Self { inner: Arc::new(inner) })
    }

    /// Proves `step` with the image of `program` within `limit`, as `Backend::prove` describes. The work stops once
    /// the limit passes, wherever it is. The proof's `prover_fallback` and `prover_unplaced` resolve when the limit
    /// passes, whether an attempt is running then or one failed before it.
    /// Error cases:
    /// - the backend has no image of `program`, or no service account key
    /// - a read of a proof that an earlier instance finished fails
    /// - every placement fails, the proof fails or its instance stops before it reports, or the proof runs past its
    ///   limit
    /// - the parts cannot be read back, or state another statement than the step's
    async fn proved(self, step: Arc<Step>, program: B256, limit: Limit) -> anyhow::Result<Proof> {
        let image = self.inner.images.iter().find(|(held, _)| *held == program).map(|(_, image)| image.clone());
        let image = image.with_context(|| format!("no prover image of program {program}"))?;
        let hash = keccak256(&step.statement);
        let waiter = limit.clone();
        tokio::select! {
            proved = self.find_or_prove(&step, hash, (&image, program)) => {
                if proved.is_err() {
                    self.resolve_at_limit(hash, waiter);
                }
                proved
            }
            () = past(limit) => {
                resolve_placement_alerts(hash);
                bail!("the proof ran past its limit")
            }
        }
    }

    /// Resolves the placement alerts of the proof whose statement hashes to `hash` once `limit` passes, in a task of
    /// its own. A failed attempt returns before its limit. The queue tries the proof again only when a game asks, and
    /// no game asks once its proof window has closed. So no attempt may be running when the limit passes. One task
    /// waits for each proof, however many of its attempts fail. Outside a runtime, nothing waits.
    fn resolve_at_limit(&self, hash: B256, limit: Limit) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        if !lock(&self.inner.expiring).insert(hash) {
            return;
        }
        let inner = Arc::clone(&self.inner);
        let waits = async move {
            past(limit).await;
            lock(&inner.expiring).remove(&hash);
            resolve_placement_alerts(hash);
        };
        runtime.spawn(waits.instrument(Span::current()));
    }

    /// Returns the step's proof that the work directory or the bucket holds, or else proves it on an instance.
    /// Error cases:
    /// - as `Cloud::proved`, but for the limit
    async fn find_or_prove(&self, step: &Step, hash: B256, image: (&str, B256)) -> anyhow::Result<Proof> {
        let inner = &self.inner;
        let dir = inner.work_dir.join(hex::encode(hash));
        // On the trading server, the host controls the work directory. False parts with the step's statement cost only
        // the gas of a feed that the verifier rejects, since the verifier checks every byte. The host could stop the
        // proof as well by cutting the network.
        if let Ok(read) = read_parts(&dir.join("parts")).await
            && read.statement == step.statement
        {
            info!(dir = %dir.display(), "reading back the step's proof made before");
            return Ok(read);
        }
        let api = inner.api.as_ref().map_err(|why| anyhow!("{why}"))?;
        let objects = format!("{}/{}", inner.prefix, hex::encode(hash));
        if let Some(read) = self.made_before(api, &objects, &dir, &step.statement).await? {
            return Ok(read);
        }
        self.prove_on_instance(api, (step, hash), image, &objects, &dir).await
    }

    /// Returns the proof under `objects` that an earlier instance finished, as one that a stopped run left in the
    /// bucket. The `done` object holds the name of the instance whose parts are all uploaded. There is no such proof,
    /// and the step is proved again, in these cases:
    /// - there is no `done` object, or it holds no instance's name;
    /// - the instance's parts are missing or do not read;
    /// - the parts state another statement than `statement`.
    ///
    /// Error cases:
    /// - a read of the bucket fails, so that the queue tries again rather than proving again
    async fn made_before(
        &self,
        api: &Api,
        objects: &str,
        dir: &Path,
        statement: &[u8],
    ) -> anyhow::Result<Option<Proof>> {
        let done = format!("{objects}/done");
        let named = match retried(|| api.download(&done, MAX_MARKER)).await {
            Ok(named) => named,
            Err(e) if e.is::<TooLarge>() => {
                warn!(objects, "the proof's done object is too large to hold a name, so the step is proved again");
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let Some(named) = named else { return Ok(None) };
        let Some(name) = instance_name(&named) else {
            warn!(objects, "the proof's done object holds no instance's name, so the step is proved again");
            return Ok(None);
        };
        match self.read_back(api, &format!("{objects}/{name}"), dir).await {
            Ok(read) if read.statement == statement => {
                info!(instance = name, "reading back the step's proof that an earlier instance made");
                Ok(Some(read))
            }
            Ok(_) => {
                warn!(
                    instance = name,
                    "the earlier instance's proof states another statement, so the step is proved again"
                );
                Ok(None)
            }
            Err(e) if e.is::<Missing>() => {
                warn!(
                    instance = name,
                    "the earlier instance's proof cannot be read back, so the step is proved again: {e:#}"
                );
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// Proves the step, whose statement hashes to `hash`, on an instance running `image`, which holds the guest of
    /// `program`. The input is under `objects`, and the parts, read from the instance's own prefix, go into `dir`.
    /// Error cases:
    /// - as `Cloud::proved`, but for the limit
    async fn prove_on_instance(
        &self,
        api: &Api,
        (step, hash): (&Step, B256),
        image: (&str, B256),
        objects: &str,
        dir: &Path,
    ) -> anyhow::Result<Proof> {
        let input = format!("{objects}/input");
        retried(|| api.upload(&input, step.input.clone())).await?;
        let running = self.place(api, hash, image, objects).await?;
        let own = running.objects(objects);
        let outcome = self.await_status(api, &running, &own).await;
        if outcome.is_err() {
            lock(&self.inner.failed).entry(hash).or_default().insert(running.index);
        }
        // Dropping the instance logs its cost and deletes it.
        drop(running);
        info!(alert_resolved = "prover_fallback", proof = %hash, "the proof's instance ended");
        outcome?;
        let read = self.read_back(api, &own, dir).await?;
        ensure!(read.statement == step.statement, "the proof states another statement than the one computed natively");
        lock(&self.inner.failed).remove(&hash);
        Ok(read)
    }

    /// Starts the proof's instance in the first placement that the cloud does not reject and whose prover starts
    /// within the boot timeout, which counts from when the side asks for the instance. Placements on which the proof
    /// has not failed go first, each group in the config's order. The instance runs `image`, which holds the guest of
    /// `program`, on the input under `objects`. Each placement passed over pages Warning `prover_fallback`.
    /// Error cases:
    /// - every placement fails, which pages Critical `prover_unplaced`
    async fn place(&self, api: &Api, hash: B256, image: (&str, B256), objects: &str) -> anyhow::Result<Running> {
        let inner = &self.inner;
        let failed = lock(&inner.failed).get(&hash).cloned().unwrap_or_default();
        let mut order: Vec<usize> = (0..inner.placements.len()).collect();
        order.sort_by_key(|index| failed.contains(index));
        let mut passed = Vec::new();
        for (tried, index) in order.into_iter().enumerate() {
            let placement = &inner.placements[index];
            if tried > 0 {
                let last = passed.last().map(String::as_str).unwrap_or_default();
                warn!(alert = "prover_fallback", proof = %hash, "the cloud prover falls back to {} in {}: {last}",
                    placement.machine_type, placement.zone);
            }
            let name = format!("{}-{}-{:08x}", inner.prefix, &hex::encode(hash)[..12], rand::random::<u32>());
            // An instance that does not start is dropped at the end of its turn, which deletes it in case the cloud
            // created it after all.
            let mut running = Running::new(Arc::clone(&self.inner), index, name);
            let body = self.instance_body(&running.name, placement, image, (objects, hash));
            let deadline = running.since + inner.boot_timeout;
            let started = tokio::time::timeout_at(deadline, async {
                match api.insert(&placement.zone, &body).await {
                    Inserted::NotCreated(why) => Err(format!("was not created: {why}")),
                    Inserted::Created => running.until_started(api, objects).await,
                }
            })
            .await;
            let why = match started {
                Ok(Ok(())) => {
                    info!(alert_resolved = "prover_unplaced", proof = %hash, "the proof's instance runs");
                    return Ok(running);
                }
                Ok(Err(why)) => why,
                Err(_) => format!("did not start its prover within {:?}: {}", inner.boot_timeout, running.booting),
            };
            passed.push(format!("{} in {} {why}", placement.machine_type, placement.zone));
        }
        let tried = passed.join("; ");
        error!(alert = "prover_unplaced", proof = %hash, "no cloud prover instance starts for the proof: {tried}");
        bail!("no cloud prover instance starts: {tried}")
    }

    /// Waits until the instance reports the proof under its own prefix `own`. A failed read is tried again at the next
    /// poll.
    /// Error cases:
    /// - the instance reports a status other than 0, with the tail of the proof's log
    /// - the instance stops or is gone before it reports
    /// - `READ_FAILURES` reads in a row fail
    async fn await_status(&self, api: &Api, running: &Running, own: &str) -> anyhow::Result<()> {
        let mut failures = 0;
        loop {
            let read = match running.status(api, own).await {
                Ok(Some(code)) => return self.outcome(api, own, code).await,
                Ok(None) => api.state(&running.placement.zone, &running.name).await,
                Err(e) => Err(e),
            };
            let ended = match read {
                Ok(InstanceState::Starting | InstanceState::Running) => None,
                Ok(InstanceState::Stopped(state)) => Some(format!("reads {state}")),
                Ok(InstanceState::Gone) => Some("is gone".to_owned()),
                Err(e) => {
                    failures += 1;
                    ensure!(
                        failures < READ_FAILURES,
                        "{failures} reads in a row failed while the instance proved: {e:#}"
                    );
                    tokio::time::sleep(STATUS_POLL).await;
                    continue;
                }
            };
            failures = 0;
            if let Some(ended) = ended {
                // The status may have come in since the read above.
                if let Ok(Some(code)) = running.status(api, own).await {
                    return self.outcome(api, own, code).await;
                }
                let tail = self.log_tail(api, own).await;
                bail!("the instance {} {ended} before it reported the proof: {tail}", running.name);
            }
            tokio::time::sleep(STATUS_POLL).await;
        }
    }

    /// Returns the outcome of the status `code` that the instance reported under its own prefix `own`.
    /// Error cases:
    /// - the status is not 0, with the tail of the proof's log
    async fn outcome(&self, api: &Api, own: &str, code: i32) -> anyhow::Result<()> {
        ensure!(code == 0, "the proof failed with status {code}: {}", self.log_tail(api, own).await);
        Ok(())
    }

    /// Returns the last `LOG_TAIL` bytes of the log under the instance's own prefix `own`, or why it cannot be read.
    async fn log_tail(&self, api: &Api, own: &str) -> String {
        let log = format!("{own}/prove.log");
        match retried(|| api.download(&log, MAX_OBJECT)).await {
            Ok(Some(log)) => String::from_utf8_lossy(&log[log.len().saturating_sub(LOG_TAIL)..]).into_owned(),
            Ok(None) => "no log was uploaded".to_owned(),
            Err(e) => format!("the log cannot be read: {e:#}"),
        }
    }
}

impl Backend for Cloud {
    fn programs(&self) -> BoxFuture<'_, anyhow::Result<Vec<B256>>> {
        Box::pin(async move { Ok(self.inner.images.iter().map(|(program, _)| *program).collect()) })
    }

    fn prove(&self, step: Arc<Step>, program: B256, limit: Limit) -> BoxFuture<'static, anyhow::Result<Proof>> {
        Box::pin(self.clone().proved(step, program, limit))
    }
}

/// Resolves the `prover_fallback` and `prover_unplaced` alerts of the proof whose statement hashes to `hash`, since
/// the proof ran past its limit.
fn resolve_placement_alerts(hash: B256) {
    info!(alert_resolved = "prover_fallback", proof = %hash, "the proof ran past its limit");
    info!(alert_resolved = "prover_unplaced", proof = %hash, "the proof ran past its limit");
}

/// Returns the instance's name that `named` holds, or none when it holds no name that the side could have given. A
/// name reads only as a path under the proof's own prefix.
fn instance_name(named: &[u8]) -> Option<&str> {
    let name = std::str::from_utf8(named).ok()?.trim();
    let legal = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    (name.len() <= 63 && name.starts_with(|c: char| c.is_ascii_lowercase()) && name.chars().all(legal)).then_some(name)
}

/// Returns once `limit` passes, following each move of it. A limit whose sender is gone stays where it is. When the
/// timer fires as the limit moves, the moved limit counts.
async fn past(mut limit: Limit) {
    loop {
        let until = *limit.borrow_and_update();
        tokio::select! {
            biased;
            changed = limit.changed() => {
                if changed.is_err() {
                    tokio::time::sleep_until(until).await;
                    return;
                }
            }
            () = tokio::time::sleep_until(until) => {
                if *limit.borrow() <= until {
                    return;
                }
            }
        }
    }
}

/// Runs `call` up to `ATTEMPTS` times, `RETRY_WAIT` apart, and returns its first success. An object over its download's
/// limit is not read again.
/// Error cases:
/// - every attempt fails, with the last attempt's error
/// - an attempt finds an object over its limit, as `TooLarge`
async fn retried<T, F: Future<Output = anyhow::Result<T>>>(mut call: impl FnMut() -> F) -> anyhow::Result<T> {
    let mut attempt = 1;
    loop {
        match call().await {
            Ok(value) => return Ok(value),
            Err(e) if attempt >= ATTEMPTS || e.is::<TooLarge>() => return Err(e),
            Err(_) => {
                attempt += 1;
                tokio::time::sleep(RETRY_WAIT).await;
            }
        }
    }
}

/// Locks `mutex`. No code panics while it holds one of the backend's locks.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("the cloud prover's lock")
}
