//! A member's wait for its turn against a stand-in registry, schedule, posted heads and trusted time,
//! stand-in operators serving the signed stream over TLS, and a stand-in archive: it follows the
//! operator in effect and moves at a turn's boundary, bootstraps an empty copy from the archive, pages
//! a posted head its copy contradicts, and holds once its keys are sealed for its turn.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::bail;
use axum::Router;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::http::{StatusCode, Uri};
use axum::response::IntoResponse;
use axum::routing::get;
use engine_core::Fixed;
use engine_core::command::Command;
use engine_core::eip712::B256;
use engine_core::types::{AccountId, Millis};
use engine_wire::{Connection, Deployment, FRAME_VERSION, SignedFrame};
use tokio::net::TcpListener;

use super::*;
use crate::checkpoints::{CurrentRelease, HandoverSource, Observation, VaultState};
use crate::config::NodeConfig;
use crate::limits::ApiLimits;
use crate::log::{Checkpoint, Offset};
use crate::log_heads::Head;
use crate::metrics::Metrics;
use crate::node::member::Handed;
use crate::tee::keys::KeySet;
use crate::tee::sealing::{KeyStore, MockSealer, Release};
use crate::tee::{EnclaveKey, MockAttestor};
use crate::test_support::{TestSequencer, capture_alerts, dev_config, log_entries, log_messages, scratch_dir};
use crate::trusted_time::Sample;

/// This member's stand-in launch measurement, and the generation its turn's keys are sealed in.
const DIGEST: [u8; 48] = [0x5e; 48];
const GENERATION: u64 = 7;
/// The boundaries of the turns the stand-in schedule draws: another member's, a second member's,
/// then this one's.
const FIRST: Millis = 1_000_000;
const SECOND: Millis = 2_000_000;
const OWN: Millis = 3_000_000;
/// The boundary of the turn after this member's, another member's.
const AFTER: Millis = 4_000_000;

mod copies;
mod episodes;
mod following;
mod moved;
mod moving;
mod provisional;
mod rollback;
mod snapshot;
mod stop;
mod take;
mod upkeep;
mod warm;

// ── Helpers ──

/// The stand-ins a member reads, and its config.
struct Fixture {
    cfg: NodeConfig,
    /// The operator's log, which its stand-ins serve.
    log: std::path::PathBuf,
    /// This member's sealed keys.
    keys: std::path::PathBuf,
    registry: Registry,
    heads: Heads,
    time: Time,
}

impl Fixture {
    /// A member whose copy holds the operator's log as it stood, when `copied`, or nothing, with the
    /// archive of the operator's log as its mirror.
    async fn start(name: &str, copied: bool) -> Self {
        let log = scratch_dir(&format!("{name}-operator"));
        let node = TestSequencer::start(&log, 1024);
        for _ in 0..12 {
            node.submit(Command::Tick).await;
        }
        node.stop().await;
        let copy = scratch_dir(&format!("{name}-copy"));
        if copied {
            std::fs::create_dir_all(&copy).unwrap();
            for file in std::fs::read_dir(&log).unwrap().map(Result::unwrap) {
                std::fs::copy(file.path(), copy.join(file.file_name())).unwrap();
            }
        }
        let keys = scratch_dir(&format!("{name}-keys"));
        let mirror = archive(&log).await;
        let mut cfg = dev_config();
        cfg.operator.rotation_enabled = true;
        cfg.tee.use_published_mock_key = false;
        cfg.tee.sealing = Some(
            toml::from_str(&format!(
                "dir = {:?}\n[handover]\nlisten = '127.0.0.1:0'\nmirrors = [{mirror:?}]\ndanger_accept_invalid_certs = true",
                keys.display().to_string()
            ))
            .unwrap(),
        );
        cfg.node.log_dir = copy;
        cfg.history.dir = scratch_dir(&format!("{name}-history"));
        let time = Time::default();
        let registry = Registry { time: time.clone(), ..Registry::default() };
        Self { cfg, log, keys, registry, heads: Heads::default(), time }
    }

    /// The member, reading the stand-ins.
    fn member(&self) -> Member<'_, Registry, Heads, Time> {
        let sealer = MockSealer { launch_digest: DIGEST };
        Member {
            cfg: &self.cfg,
            metrics: Arc::new(Metrics::new()),
            vault: self.registry.clone(),
            heads: Some(self.heads.clone()),
            time: self.time.clone(),
            sealer: Box::new(sealer),
            attestor: Box::new(MockAttestor),
            collateral: Arc::new(crate::handover::evidence::CollateralCache::new(
                crate::handover::evidence::PREFETCH_REUSE,
            )),
            release: self.release(),
            sample: None,
            start: crate::node::KeyStart { mock_launch_digest: Some(DIGEST), ..Default::default() },
            handed: None,
            episodes: Default::default(),
            stopping: Default::default(),
            checked: Default::default(),
            operator_keys: Default::default(),
            provisional: Default::default(),
            answering: None,
            fallback: Default::default(),
            sends: Default::default(),
            delivered: None,
            warm: None,
            clock: Arc::new(crate::clock::SystemClock),
        }
    }

    /// This member's release.
    fn release(&self) -> Release {
        Release { launch_digest: DIGEST, config_sha256: self.cfg.file_sha256 }
    }

    /// A stand-in operator serving the operator's log over TLS: from the start of the log too, when
    /// `from_start`.
    async fn operator(&self, from_start: bool) -> Operator {
        Operator::start(self.log.clone(), from_start).await
    }

    /// Seals this member's keys in its turn's generation, as its earlier holding left them.
    fn seal_own_turn(&self) {
        let sealer = MockSealer { launch_digest: DIGEST };
        KeyStore::create(&self.keys, &sealer, self.cfg.file_sha256, GENERATION, KeySet::generate().unwrap()).unwrap();
        self.registry.draw(self.release().id());
    }
}

/// The registry, the schedule and the vault, as the member reads them: two turns drawn for other
/// members, then, once drawn, this member's, taken over from `source` when set, the turn before it
/// from `prior` when set. As the schedule does, it draws a turn only once trusted time, its block
/// time here, reaches the boundary of the turn before it.
#[derive(Clone, Default)]
struct Registry {
    time: Time,
    hostname: Arc<Mutex<String>>,
    /// The signer the latest view names while a change of signer is not final, if any.
    moving: Arc<Mutex<Option<AccountId>>>,
    own: Arc<Mutex<Option<[u8; 32]>>>,
    source: Arc<Mutex<Option<HandoverSource>>>,
    prior: Arc<Mutex<Option<HandoverSource>>>,
    /// A transient failure of the vault read after the next one.
    flaky: take::Flaky,
    /// The vault's finalized checkpoint, if it holds one.
    finalized: Arc<Mutex<Option<(u64, String)>>>,
}

impl Registry {
    /// Names `host` as the operator in effect's API hostname.
    fn name(&self, host: &str) {
        *self.hostname.lock().unwrap() = host.into();
    }

    /// Names `source` as the member this member's turn takes over from.
    fn source(&self, source: HandoverSource) {
        *self.source.lock().unwrap() = Some(source);
    }

    /// Names `source` as the member the turn before this member's took over from.
    fn prior(&self, source: HandoverSource) {
        *self.prior.lock().unwrap() = Some(source);
    }

    /// Draws this member's turn, for `release`.
    fn draw(&self, release: [u8; 32]) {
        *self.own.lock().unwrap() = Some(release);
    }

    /// The drawn turns: two other members', this one's once drawn, and another member's after it.
    fn turns(&self) -> Vec<ScheduledTurn> {
        let turn = |turn, boundary, release, generation| ScheduledTurn {
            turn,
            boundary,
            candidate: AccountId([turn as u8; 20]),
            admin_key: AccountId([turn as u8; 20]),
            admin_pq_key_id: alloy::primitives::B256::ZERO,
            release,
            generation,
            set: 1,
            source: None,
        };
        let own = self.own.lock().unwrap().unwrap_or([0x0b; 32]);
        let own = ScheduledTurn { source: self.source.lock().unwrap().clone(), ..turn(12, OWN, own, GENERATION) };
        let after = turn(13, AFTER, [0x0d; 32], GENERATION + 1);
        let second = ScheduledTurn { source: self.prior.lock().unwrap().clone(), ..turn(11, SECOND, [0x0b; 32], 2) };
        vec![turn(10, FIRST, [0x0a; 32], 1), second, own, after]
    }
}

impl CheckpointChain for Registry {
    async fn state(&self, view: View) -> anyhow::Result<VaultState> {
        self.flaky.read()?;
        let moving = self.moving.lock().unwrap().filter(|_| matches!(view, View::Latest));
        Ok(VaultState {
            height: 1,
            signer: moving.unwrap_or(AccountId(EnclaveKey::test_key().address())),
            checkpoint: self.finalized.lock().unwrap().clone(),
            balance: Fixed::ZERO,
            deposits: 0,
            deposited: Fixed::ZERO,
            distributions_paid: Fixed::ZERO,
        })
    }

    async fn post(&self, _checkpoint: &Checkpoint) -> anyhow::Result<()> {
        bail!("this vault takes no checkpoints")
    }

    async fn current_release(&self, _at: &Observation) -> anyhow::Result<CurrentRelease> {
        Ok(CurrentRelease { id: [0x0a; 32], generation: 1 })
    }

    async fn operator_hostname(&self) -> anyhow::Result<String> {
        Ok(self.hostname.lock().unwrap().clone())
    }

    async fn reassignments(&self, _turns: std::ops::Range<u64>) -> anyhow::Result<Vec<crate::checkpoints::Assigned>> {
        Ok(Vec::new())
    }

    /// The test sequencer's ML-DSA key id, for every epoch.
    async fn epoch_pq_ids(&self, _at: &Observation, epochs: &[u64]) -> anyhow::Result<Vec<[u8; 32]>> {
        Ok(vec![EnclaveKey::test_key().pq_public_key().key_id(); epochs.len()])
    }

    async fn scheduled_turn(&self, _at: &Observation, now_ms: Millis) -> anyhow::Result<Option<ScheduledTurn>> {
        let turns = self.turns();
        let reached = self.time.now_ms();
        let drawn = turns.iter().position(|turn| turn.boundary > reached).map_or(turns.len(), |next| next + 1);
        Ok(turns.into_iter().take(drawn).filter(|turn| turn.boundary <= now_ms).max_by_key(|turn| turn.boundary))
    }
}

/// The latest posted log head, of signer epoch 1, and the heads whose ML-DSA half fails.
#[derive(Clone, Default)]
struct Heads(Arc<Mutex<Option<Head>>>, Arc<Mutex<Vec<Head>>>);

impl PostedHead for Heads {
    async fn posted_head(&self) -> anyhow::Result<Option<(u64, Head)>> {
        Ok(self.0.lock().unwrap().map(|head| (1, head)))
    }

    async fn verdict(
        &self,
        _epoch: u64,
        head: Head,
        _key: Option<&engine_wire::PqPublicKey>,
    ) -> anyhow::Result<crate::log_heads::pq::Verdict> {
        Ok(match self.1.lock().unwrap().contains(&head) {
            true => crate::log_heads::pq::Verdict::Forged("its ML-DSA half does not verify".into()),
            false => crate::log_heads::pq::Verdict::Signed,
        })
    }
}

/// Trusted time, as the test sets it: standing still, or running on from the instant it was set.
#[derive(Clone, Default)]
struct Time(Arc<Mutex<(Millis, Option<std::time::Instant>)>>);

impl Time {
    fn set(&self, ms: Millis) {
        *self.0.lock().unwrap() = (ms, None);
    }

    /// Sets trusted time to `ms` from now on, running on with the monotonic clock as a sample's reach
    /// does: the instant it was set.
    fn run_from(&self, ms: Millis) -> std::time::Instant {
        let now = std::time::Instant::now();
        *self.0.lock().unwrap() = (ms, Some(now));
        now
    }

    /// The trusted time the test set, as it stands now.
    fn now_ms(&self) -> Millis {
        let (ms, from) = *self.0.lock().unwrap();
        ms + from.map_or(0, |from| from.elapsed().as_millis() as Millis)
    }
}

impl Sampling for Time {
    async fn sample(&self) -> anyhow::Result<Sample> {
        let (ms, from) = *self.0.lock().unwrap();
        Ok(Sample { at: from.unwrap_or_else(std::time::Instant::now), earliest_ms: ms, latest_ms: ms + 1_000 })
    }
}

/// A stand-in operator: the operator's log, signed as its stream signs it, over TLS on loopback, and
/// the published mock key's attestation, whose ML-DSA key a member takes for the stream's chain points.
struct Operator {
    host: String,
    connected: Arc<AtomicUsize>,
    /// The enclave address the stand-in's attestation names.
    enclave: Arc<Mutex<[u8; 20]>>,
    /// The secret of the key the stand-in signs its frames with, the published mock key's unless a test
    /// names another.
    signer: Arc<Mutex<[u8; 32]>>,
}

impl Operator {
    /// Serves `/v1/stream` from the log in `log`, closing each connection once it has sent the entries
    /// from the requested seq; a request from seq 0 gets nothing unless `from_start`.
    async fn start(log: std::path::PathBuf, from_start: bool) -> Self {
        Self::serve(log, from_start, false).await
    }

    /// `start` from the start of the log, holding each connection open once its entries are sent, as a
    /// live operator's stream stays open: a stint following it runs its whole budget.
    async fn live(log: std::path::PathBuf) -> Self {
        Self::serve(log, true, true).await
    }

    /// `start`, holding each connection open once its entries are sent when `held`.
    async fn serve(log: std::path::PathBuf, from_start: bool, held: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let connected = Arc::new(AtomicUsize::new(0));
        let (counted, from_start) = (connected.clone(), Arc::new(AtomicBool::new(from_start)));
        let enclave = Arc::new(Mutex::new(EnclaveKey::test_key().address()));
        let signer = Arc::new(Mutex::new([0x43; 32]));
        let signing = signer.clone();
        let app = Router::new()
            .route(
                "/v1/stream",
                get(move |ws: WebSocketUpgrade, uri: Uri| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    let (log, from_start) = (log.clone(), from_start.load(Ordering::SeqCst));
                    let key = *signing.lock().unwrap();
                    async move { ws.on_upgrade(move |socket| stream(socket, uri, log, from_start, held, key)) }
                }),
            )
            .route("/v1/attestation", attestation(enclave.clone()));
        let api = dev_config().api;
        let (tls, limits) = (crate::tls::TlsIdentity::generate().unwrap(), Arc::new(ApiLimits::new(&api)));
        tokio::spawn(async move { crate::tls::serve(listener, tls.acceptors, app, limits, api).await });
        Self { host, connected, enclave, signer }
    }

    /// Signs its frames with the key holding `secret`, as an enclave under that key does, and returns its
    /// address, which the stand-in's attestation names only when the test sets it so.
    fn sign_as(&self, secret: [u8; 32]) -> [u8; 20] {
        *self.signer.lock().unwrap() = secret;
        EnclaveKey::from_secret(&secret).address()
    }

    fn connections(&self) -> usize {
        self.connected.load(Ordering::SeqCst)
    }

    /// Waits until the stand-in has taken `count` connections.
    async fn wait_for_connections(&self, count: usize) {
        crate::test_support::wait_for("the member's connections", async {
            while self.connections() < count {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await;
    }
}

/// Sends the log's entries from the seq the request names, each frame signed by the key holding `secret` and
/// bound to the request, then closes, or, when `held`, waits for the member to.
async fn stream(
    mut socket: axum::extract::ws::WebSocket,
    uri: Uri,
    log: std::path::PathBuf,
    from_start: bool,
    held: bool,
    secret: [u8; 32],
) {
    let path = uri.path_and_query().map(|query| query.as_str().to_owned()).unwrap_or_default();
    let field = |name: &str| path.split(['?', '&']).find_map(|part| part.strip_prefix(name)).map(str::to_owned);
    let challenge = engine_wire::parse_challenge(&field("challenge=").unwrap()).unwrap();
    let from: u64 = field("from=").unwrap().parse().unwrap();
    let connection = Connection::new(challenge, &path);
    let deployment = Deployment { chain_id: 31_337, vault: [0; 20] };
    let key = EnclaveKey::from_secret(&secret);
    let messages = if from > 0 || from_start { log_messages(&log, Offset::start_of(from)) } else { Vec::new() };
    let mut previous = [0u8; 32];
    for (n, msg) in messages.into_iter().enumerate() {
        let time = 1_700_000_000_000u64;
        let digest = engine_wire::frame_digest(&deployment, &connection, &previous, n as u64, time, &msg);
        let signed = key.sign_hybrid(digest).unwrap();
        previous = digest;
        let frame = serde_json::to_string(&SignedFrame {
            v: FRAME_VERSION,
            n: n as u64,
            time,
            head: None,
            msg,
            sig: signed.ecdsa,
            pq: Some(signed.pq),
        })
        .unwrap();
        if socket.send(Message::Text(frame.into())).await.is_err() {
            return;
        }
    }
    if held {
        while let Some(Ok(_)) = socket.recv().await {}
        return;
    }
    let _ = socket.send(Message::Close(None)).await;
}

/// Serves the completed segments of the log in `log` and their manifest as an archive mirror, over
/// plain HTTP on loopback: its base URL.
async fn archive(log: &std::path::Path) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log = log.to_owned();
    let app = Router::new().route(
        "/v1/archive/{file}",
        get(move |axum::extract::Path(file): axum::extract::Path<String>| {
            let path = log.join(&file);
            async move {
                match std::fs::read(path) {
                    Ok(bytes) => bytes.into_response(),
                    Err(_) => StatusCode::NOT_FOUND.into_response(),
                }
            }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// `GET /v1/attestation` of a stand-in operator: a mock attestation of the published mock key's ML-DSA key
/// for the address `enclave` holds, the published mock key's unless a test names another.
fn attestation(enclave: Arc<Mutex<[u8; 20]>>) -> axum::routing::MethodRouter {
    get(move || {
        let bundle = engine_verify::AttestationBundle {
            enclave_address: *enclave.lock().unwrap(),
            ..EnclaveKey::test_key().attestation_bundle([0; 32], [0; 32])
        };
        let served = crate::tee::attest_bundle(&crate::tee::MockAttestor, &bundle).unwrap();
        std::future::ready(serde_json::to_string(&served).unwrap())
    })
}
