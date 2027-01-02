//! A batch leaves the sequencer only once its sync is done, the next one is sequenced meanwhile, and
//! a failed sync stops the node. The sync is a gate the test opens, so no test sleeps to order
//! events. What the API answers a client waits for the same gate: a refusal states the state the
//! speculative engine had taken in, and the batch's `later` answers go out with its release.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc::Receiver as StdReceiver, mpsc::Sender as StdSender, mpsc::channel};
use std::time::Duration;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request as HttpRequest, StatusCode};
use engine_core::auth::{ClientAuth, RequestAuth};
use engine_core::command::{AdminCommand, Command, OrderKind, OrderRequest};
use engine_core::eip712::{self, order_hash};
use engine_core::event::Event;
use engine_core::types::{AccountId, Side};
use futures_util::FutureExt;
use k256::ecdsa::SigningKey;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tower::ServiceExt;

use super::*;
use crate::log::Manifest;
use crate::sequencer::{Reissue, Request};
use crate::test_support::{dev_config, sample_around, scratch_dir, sequencer_config};

mod refused;
mod stages;

/// What a sync does when the test lets it.
pub(super) enum Verdict {
    Pass,
    Fail,
}

/// A running sequencer whose syncs wait for the test.
struct Gated {
    tx: mpsc::Sender<Request>,
    permits: StdSender<Verdict>,
    stream: broadcast::Receiver<Arc<StreamMsg>>,
    stats: crate::stats::Stats,
    /// Syncs the thread has started.
    syncs: Arc<AtomicUsize>,
    /// One message each time the thread starts a sync, before it waits for its verdict.
    entered: StdReceiver<()>,
    /// The log writer's manifest, as the API watches it.
    manifest: watch::Receiver<Manifest>,
    task: JoinHandle<anyhow::Result<()>>,
    /// Whether the sync thread has ended.
    sync_end: SyncEnd,
    /// The sequencer's clock.
    clock: Arc<crate::clock::test_clock::TestClock>,
}

impl Gated {
    fn start(name: &str) -> Self {
        let dir = scratch_dir(name);
        let (stream, stream_rx) = broadcast::channel(256);
        let (withdrawals, _custody) = mpsc::unbounded_channel();
        let clock = Arc::new(crate::clock::test_clock::TestClock::default());
        let (manifest_tx, manifest) = watch::channel(Manifest::default());
        let cfg = crate::sequencer::SequencerConfig { clock: clock.clone(), ..sequencer_config(&dir, manifest_tx) };
        let mut seq =
            Sequencer::recover(cfg, Arc::new(crate::tee::EnclaveKey::test_key()), stream, withdrawals).unwrap();
        let stats = crate::test_support::stats();
        seq.track_stats(stats.clone());
        let (permits, verdicts): (StdSender<Verdict>, StdReceiver<Verdict>) = channel();
        let verdicts = Mutex::new(verdicts);
        let syncs = Arc::new(AtomicUsize::new(0));
        let counted = syncs.clone();
        let (entering, entered) = channel();
        seq.pipeline_with_syncs(move |job| {
            _ = entering.send(());
            let verdict = verdicts.lock().unwrap().recv();
            match verdict {
                Ok(Verdict::Pass) => {
                    counted.fetch_add(1, Ordering::SeqCst);
                    job.sync()
                }
                _ => anyhow::bail!("the disk failed"),
            }
        })
        .unwrap();
        let weighting = dev_config().genesis.params.toxicity.notional.expect("the dev config weighs by notional");
        seq.carry_toxicity_notional(weighting).unwrap();
        seq.activate_protocol().unwrap();
        seq.genesis(&dev_config().genesis).unwrap();
        seq.trust(sample_around(clock.as_ref())).unwrap();
        let sync_end = seq.log_sync_end().expect("the sync thread runs");
        let (tx, rx) = mpsc::channel(64);
        let task = tokio::spawn(seq.run(rx));
        Self { tx, permits, stream: stream_rx, stats, syncs, entered, manifest, task, sync_end, clock }
    }

    /// Ticks, each synced on its own, until the next command opens a segment, so a test's batches
    /// share syncs whatever the genesis's length: a segment's seal rides the sync of the batch that
    /// ends it.
    async fn align_to_segment(&self) {
        while self.applied().await.map_or(0, |seq| seq + 1) % crate::test_support::SEGMENT_COMMANDS != 0 {
            let reply = self.tick().await;
            self.sync_started();
            self.permits.send(Verdict::Pass).unwrap();
            timeout(Duration::from_secs(10), reply).await.expect("an aligning tick is released").unwrap();
        }
    }

    /// Waits until the sync thread has started a sync and is waiting for its verdict.
    fn sync_started(&self) {
        self.entered.recv_timeout(Duration::from_secs(10)).expect("the sync thread starts a sync");
    }

    /// Submits a tick and returns its reply.
    async fn tick(&self) -> oneshot::Receiver<Vec<Event>> {
        let (reply, rx) = oneshot::channel();
        self.tx.send(Request::Submit { cmd: Command::Tick, reply: Some(reply) }).await.unwrap();
        rx
    }

    /// The last seq the sequencer has applied, durable or not.
    async fn applied(&self) -> Option<u64> {
        let (reply, rx) = oneshot::channel();
        let query: crate::sequencer::Query = Box::new(move |engine| {
            let _ = reply.send(engine.last_seq());
        });
        self.tx.send(Request::Query(query)).await.unwrap();
        timeout(Duration::from_secs(10), rx).await.expect("the sequencer answers").unwrap()
    }

    /// The last seq the stats worker's copy has applied, as a view reads it.
    async fn viewed(&self) -> Option<u64> {
        let (reply, rx) = oneshot::channel();
        let reader = self.stats.reader().expect("the worker runs");
        assert!(reader.read(Box::new(move |engine| _ = reply.send(engine.last_seq()))).is_ok());
        timeout(Duration::from_secs(10), rx).await.expect("the worker answers").unwrap()
    }
}

/// Returns whether `pending` has no answer yet, 150 ms after the check starts. When `pending` is a route's future and
/// not a channel, the route runs on this task while the check waits.
async fn silent<F: Future + Unpin>(pending: &mut F) -> bool {
    timeout(Duration::from_millis(150), pending).await.is_err()
}

/// Returns the status that `route` answers, failing with `what` unless it answers within ten seconds.
async fn answered<F, E>(route: F, what: &str) -> StatusCode
where
    F: Future<Output = Result<axum::response::Response, E>>,
    E: std::fmt::Debug,
{
    timeout(Duration::from_secs(10), route).await.expect(what).unwrap().status()
}

/// The reply of a released batch, failing with `what` unless it arrives within ten seconds.
async fn released<T>(reply: oneshot::Receiver<T>, what: &str) -> T {
    timeout(Duration::from_secs(10), reply).await.unwrap_or_else(|_| panic!("{what}")).expect(what)
}

/// The node's API client surface over `node`: the same request channel and log manifest, with
/// signatures enforced under the chain and vault the sequencer config records.
fn api_over(node: &Gated) -> crate::api::ApiState {
    let (mut api, _unread) = crate::api::tests::api_state(true);
    api.tx = node.tx.clone();
    api.manifest = node.manifest.clone();
    api.auth = ClientAuth::Eip712 { chain_id: 31337, vault: AccountId([0; 20]) };
    api
}

#[tokio::test(flavor = "multi_thread")]
async fn the_released_head_announced_is_the_batchs_own_not_a_later_one() {
    let dir = scratch_dir("pipeline-head-watch");
    let (stream, _) = broadcast::channel(256);
    let (withdrawals, _custody) = mpsc::unbounded_channel();
    let clock = Arc::new(crate::clock::test_clock::TestClock::default());
    let cfg = crate::sequencer::SequencerConfig {
        clock: clock.clone(),
        ..sequencer_config(&dir, watch::channel(Manifest::default()).0)
    };
    let mut seq = Sequencer::recover(cfg, Arc::new(crate::tee::EnclaveKey::test_key()), stream, withdrawals).unwrap();
    let (heads_tx, heads) = watch::channel(crate::log_heads::Head::default());
    seq.log_heads = Some(crate::log_heads::Publisher::for_test(heads_tx, Default::default()));
    let syncs = Arc::new(AtomicUsize::new(0));
    let counted = syncs.clone();
    let (permits, verdicts): (StdSender<()>, StdReceiver<()>) = channel();
    let verdicts = Mutex::new(verdicts);
    let (entering, entered) = channel();
    seq.pipeline_with_syncs(move |job| {
        _ = entering.send(());
        verdicts.lock().unwrap().recv().unwrap();
        counted.fetch_add(1, Ordering::SeqCst);
        job.sync()
    })
    .unwrap();
    let weighting = dev_config().genesis.params.toxicity.notional.expect("the dev config weighs by notional");
    seq.carry_toxicity_notional(weighting).unwrap();
    seq.activate_protocol().unwrap();
    seq.genesis(&dev_config().genesis).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    // Two batches staged while both syncs are held; the second's head must not leak into the first's release,
    // though the first finishes after the second is staged. The expected heads are read off the sequencer's
    // own state before each stage, each tick sealed first, as a head names only a sealed command. The second
    // is staged once the thread is inside the first's sync, so each takes a sync of its own.
    seq.sequence(Command::Tick).unwrap().unwrap();
    seq.seal_log_end().unwrap();
    let first_head = crate::log_heads::Head { seq: seq.engine.last_seq().unwrap(), link: seq.command_prefix.into() };
    let first = seq.stage(Batch::default()).unwrap();
    assert_eq!(first.head.map(|released| released.head), Some(first_head), "a release carries its batch's head");
    seq.submit(first).unwrap();
    entered.recv_timeout(Duration::from_secs(10)).expect("the thread starts the first batch's sync");
    seq.sequence(Command::Tick).unwrap().unwrap();
    seq.seal_log_end().unwrap();
    let second_head = crate::log_heads::Head { seq: seq.engine.last_seq().unwrap(), link: seq.command_prefix.into() };
    let second = seq.stage(Batch::default()).unwrap();
    seq.submit(second).unwrap();
    assert_eq!(second_head.seq, first_head.seq + 1);

    let sync_counted = |count: usize| {
        for _ in 0..200 {
            if syncs.load(Ordering::SeqCst) == count {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the sync thread finished {count} syncs");
    };
    permits.send(()).unwrap();
    sync_counted(1);
    seq.complete(Ok(())).unwrap();
    assert_eq!(*heads.borrow(), first_head, "the first release announces the first batch's head");
    permits.send(()).unwrap();
    sync_counted(2);
    seq.complete(Ok(())).unwrap();
    assert_eq!(*heads.borrow(), second_head);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_is_released_only_after_its_sync_and_the_next_is_sequenced_meanwhile() {
    let node = Gated::start("pipeline-gated");
    // The genesis commands reached storage in line, before the loop ran.
    let before = node.applied().await;
    let mut first = node.tick().await;
    let applied = node.applied().await;
    assert!(applied > before, "the first tick is sequenced");
    // The thread is inside the first batch's sync before the second is sequenced, so each has its own.
    node.sync_started();
    assert!(silent(&mut first).await, "its reply waits for the sync");
    assert_eq!(node.viewed().await, before, "a view does not show it either");
    let mut stream = node.stream.resubscribe();

    // A second tick is sequenced while the first batch's sync is held.
    let mut second = node.tick().await;
    assert!(node.applied().await > applied, "the sequencer does not wait for the sync");
    assert!(silent(&mut second).await);
    assert!(stream.try_recv().is_err(), "nothing of either batch is on the stream");

    node.permits.send(Verdict::Pass).unwrap();
    released(first, "the first batch is released by its own sync").await;
    assert_eq!(node.viewed().await, applied, "a view sees the durable batch and not the next");
    assert!(silent(&mut second).await, "the second batch still waits for its own sync");
    node.permits.send(Verdict::Pass).unwrap();
    released(second, "the second batch is released in turn").await;
    let seqs: Vec<u64> = std::iter::from_fn(|| stream.try_recv().ok()).map(|msg| msg.offset.seq).collect();
    assert!(seqs.windows(2).all(|pair| pair[0] <= pair[1]), "the stream keeps log order: {seqs:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_sync_releases_nothing_and_stops_the_sequencer() {
    let node = Gated::start("pipeline-failed");
    let reply = node.tick().await;
    node.permits.send(Verdict::Fail).unwrap();
    let stopped = timeout(Duration::from_secs(10), node.task).await.expect("the sequencer stops").unwrap();
    let error = format!("{:#}", stopped.expect_err("a failed sync is an error"));
    assert!(error.contains("syncing the log"), "{error}");
    assert!(reply.await.is_err(), "the reply of the undurable batch is dropped, not sent");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_pipeline_takes_no_request_until_a_sync_is_done() {
    let (mut seq, permits, entered) = crate::sequencer::pipeline::hold_tests::held_sequencer("pipeline-bounded");
    // One batch per tick, each waiting on the held sync, as `run` would stage them: far more batches
    // than a slow sync leaves at 2 ms a price. The rest are staged once the thread is inside the
    // first's sync, so one verdict finishes that sync on its own.
    for staged in 0..256 {
        seq.sequence(Command::Tick).unwrap().unwrap();
        let release = seq.stage(Batch::default()).unwrap();
        seq.submit(release).unwrap();
        if staged == 0 {
            entered.recv_timeout(Duration::from_secs(10)).expect("the thread starts the first batch's sync");
        }
    }
    // Their bytes are far inside the bound, so the sequencer still takes requests.
    let (tx, mut rx) = mpsc::channel(4);
    tx.send(Request::Query(Box::new(|_| {}))).await.unwrap();
    let taken = timeout(Duration::from_millis(200), seq.next_request(&mut rx)).await.expect("inside the bound");
    assert!(matches!(taken.unwrap(), Some(Request::Query(_))));
    // Charged to the bound, the pipeline takes no request until a sync is done.
    let pipeline = seq.pipeline.as_mut().unwrap();
    assert!(pipeline.charged >= 256 * BATCH_CHARGE, "each batch is charged: {}", pipeline.charged);
    pipeline.bound = pipeline.charged;
    tx.send(Request::Query(Box::new(|_| {}))).await.unwrap();
    let held = timeout(Duration::from_millis(200), seq.next_request(&mut rx)).await;
    assert!(held.is_err(), "with the batches waiting charged to the bound, the next request waits too");
    permits.send(Verdict::Pass).unwrap();
    let taken = timeout(Duration::from_secs(10), seq.next_request(&mut rx)).await.expect("a finished sync frees it");
    assert!(matches!(taken.unwrap(), Some(Request::Query(_))));
    // Once every sync is done, nothing is charged. A batch that rotated a segment or signed a
    // checkpoint has a sync of its own, so each may take a verdict.
    for _ in 0..256 {
        permits.send(Verdict::Pass).unwrap();
    }
    seq.settle().unwrap();
    assert_eq!(seq.pipeline.as_ref().unwrap().charged, 0, "a released batch's charge is returned");
}

#[tokio::test(flavor = "multi_thread")]
async fn batches_queued_behind_a_sync_share_the_next_one() {
    let node = Gated::start("pipeline-grouped");
    node.align_to_segment().await;
    let synced = node.syncs.load(Ordering::SeqCst);
    let first = node.tick().await;
    node.applied().await;
    node.sync_started();
    // The first sync is held, so these three queue behind it.
    let mut queued = Vec::new();
    for _ in 0..3 {
        queued.push(node.tick().await);
        node.applied().await;
    }
    node.permits.send(Verdict::Pass).unwrap();
    released(first, "the first batch is released by its own sync").await;
    // One more permit is all the three need: the thread syncs the last of them, which covers the rest.
    node.permits.send(Verdict::Pass).unwrap();
    for reply in queued {
        timeout(Duration::from_secs(10), reply).await.expect("released by the shared sync").unwrap();
    }
    assert_eq!(node.syncs.load(Ordering::SeqCst), synced + 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_that_wrote_nothing_does_not_stand_in_for_the_sync_of_the_one_before_it() {
    let node = Gated::start("pipeline-empty-successor");
    let first = node.tick().await;
    node.applied().await;
    node.sync_started();
    // A batch that wrote, then one that wrote nothing but asks for a directory sync, both queued behind
    // the held sync.
    let written = node.tick().await;
    node.applied().await;
    let (reply, house) = oneshot::channel();
    node.tx.send(Request::Sync(reply)).await.unwrap();
    node.applied().await;
    for _ in 0..3 {
        node.permits.send(Verdict::Pass).unwrap();
    }
    released(first, "the first batch is released").await;
    released(written, "the batch that wrote is released").await;
    timeout(Duration::from_secs(10), house).await.expect("the sync request is answered").unwrap();
    assert_eq!(node.syncs.load(Ordering::SeqCst), 3, "the batch that wrote has its own sync");
}

#[tokio::test(flavor = "multi_thread")]
async fn batches_that_only_answer_reads_take_no_pipeline_slot() {
    let node = Gated::start("pipeline-reads");
    let first = node.tick().await;
    node.applied().await;
    node.sync_started();
    // Many read-only batches, all waiting on the one held sync.
    let mut answers = Vec::new();
    for _ in 0..=64 {
        let (reply, answer) = oneshot::channel();
        node.tx.send(Request::HouseState(reply)).await.unwrap();
        timeout(Duration::from_secs(10), node.applied()).await.expect("the sequencer still takes requests");
        answers.push(answer);
    }
    // A price is still sequenced, and every answer goes out with the sync it waited for.
    let price = node.tick().await;
    timeout(Duration::from_secs(10), node.applied()).await.expect("a price is not held behind reads");
    node.permits.send(Verdict::Pass).unwrap();
    node.permits.send(Verdict::Pass).unwrap();
    released(first, "the first batch is released").await;
    for answer in answers {
        timeout(Duration::from_secs(10), answer).await.expect("answered").unwrap();
    }
    released(price, "the price is released").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batchs_later_answers_go_out_with_its_release() {
    let node = Gated::start("pipeline-later");
    let first = node.tick().await;
    node.applied().await;
    node.sync_started();
    // Reads of the state the batch changed: payouts and a withdrawal reissue. Neither wrote anything,
    // so they ride the held batch's release. Claims are read on the root worker from a checkpoint the
    // log holds durably, so they need not wait.
    let account = AccountId([0xbb; 20]);
    let (payouts, mut payouts_rx) = oneshot::channel();
    node.tx.send(Request::AccountPayouts { account, after: None, limit: 10, reply: payouts }).await.unwrap();
    let (entitlement, mut entitlement_rx) = oneshot::channel();
    node.tx.send(Request::EntitlementClaim { account, reply: entitlement }).await.unwrap();
    let (distribution, mut distribution_rx) = oneshot::channel();
    node.tx.send(Request::DistributionClaim { account, reply: distribution }).await.unwrap();
    let (reissue, mut reissue_rx) = oneshot::channel();
    let reissue_req = Request::ReissueWithdrawal { account, nonce: 0, replaces: 0, screening: None, reply: reissue };
    node.tx.send(reissue_req).await.unwrap();
    node.applied().await;

    assert!(silent(&mut payouts_rx).await, "payouts wait for the batch's sync");
    assert!(silent(&mut reissue_rx).await, "the reissue waits");
    let entitlement = timeout(Duration::from_secs(10), &mut entitlement_rx).await.expect("answered");
    assert!(matches!(entitlement, Ok(None)), "no checkpoint proves a claim yet");
    let distribution = timeout(Duration::from_secs(10), &mut distribution_rx).await.expect("answered");
    assert!(matches!(distribution, Ok(None)), "no checkpoint proves a claim yet");

    node.permits.send(Verdict::Pass).unwrap();
    released(first, "the first batch is released").await;
    let payouts = timeout(Duration::from_secs(10), payouts_rx).await.expect("payouts answered").unwrap();
    assert!(!payouts.loaded, "mock custody holds no payout gate");
    let reissue = timeout(Duration::from_secs(10), reissue_rx).await.expect("the reissue is answered").unwrap();
    assert!(
        matches!(reissue, Reissue::Refused { .. }),
        "no screening evidence, so the reissue is refused: {reissue:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn refused_signed_and_admin_requests_wait_for_their_batchs_sync() {
    let node = Gated::start("pipeline-refusals");
    let api = api_over(&node);
    let first = node.tick().await;
    node.applied().await;
    node.sync_started();
    let expires_at = api.clock.now_ms() + 60_000;

    // The API rejects a signed order from a never-credited account after it reads the engine's state. That state
    // includes a batch whose sync the test holds. A crash before that sync finishes could lose that batch. The API logs
    // a compact record of the order, and the engine rejects the record. The order's reply waits for the sync of the
    // batch with the record.
    let stranger = SigningKey::from_slice(&[9; 32]).unwrap();
    let mut order = OrderRequest {
        account: eip712::address(stranger.verifying_key()),
        client_id: 1,
        market: 1,
        side: Side::Buy,
        qty: "0.1".parse().unwrap(),
        kind: OrderKind::Market { quoted: "100000".parse().unwrap(), max_slippage_bps: None },
        reduce_only: false,
        auth: None,
        take_profit: None,
        stop_loss: None,
        trail_bps: None,
        guaranteed_stop: false,
    };
    let hash = order_hash(&eip712::domain(31337, AccountId([0; 20])), &order, 0, expires_at);
    // A key that is not the account's signs the same order. The API rejects it with nothing logged.
    let mut imposter = order.clone();
    let signature = eip712::sign(&SigningKey::from_slice(&[7; 32]).unwrap(), &hash);
    imposter.auth = Some(RequestAuth { nonce: 0, expires_at, signature, pq: None });
    order.auth = Some(RequestAuth { nonce: 0, expires_at, signature: eip712::sign(&stranger, &hash), pq: None });
    // The operator key did not sign this admin command. The API rejects it on the first batch's state, with nothing
    // logged.
    let forged = crate::admin::sign(
        &SigningKey::from_slice(&[8; 32]).unwrap(),
        &api.operator,
        AdminCommand::SetReduceOnly { market: None, reduce_only: true },
        0,
        expires_at,
    );
    let peer = MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9)));
    let app = crate::api::router(api).layer(peer);
    // Each route runs only while the test polls it. One poll sends its query to the engine. The barrier query that the
    // test sends next returns only after the sequencer has answered the route's query, since the channel is FIFO.
    let route = |path: &'static str, body: Vec<u8>| {
        let request =
            HttpRequest::post(path).header("content-type", "application/json").body(Body::from(body)).unwrap();
        Box::pin(app.clone().oneshot(request))
    };

    // The two requests that log nothing are sent first, while the first batch's sync is held. Nothing else is sequenced
    // in this phase.
    let mut admin = route("/v1/admin", serde_json::to_vec(&forged).unwrap());
    let mut imposter = route("/v1/orders", serde_json::to_vec(&imposter).unwrap());
    assert!(admin.as_mut().now_or_never().is_none(), "the admin route queries the engine");
    assert!(imposter.as_mut().now_or_never().is_none(), "the order route queries the engine");
    node.applied().await;
    assert!(silent(&mut admin).await, "the admin refusal waits for the batch's sync");
    assert!(silent(&mut imposter).await, "the signed refusal that logs nothing waits for it too");
    node.permits.send(Verdict::Pass).unwrap();
    released(first, "the first batch is released").await;
    assert_eq!(answered(admin, "the admin refusal is answered").await, StatusCode::UNAUTHORIZED);
    assert_eq!(answered(imposter, "the imposter is answered").await, StatusCode::UNAUTHORIZED);

    // The signed order is decided while a second batch's sync is held. Its compact record goes into a later batch.
    let second = node.tick().await;
    node.sync_started();
    let before = node.applied().await;
    let mut signed = route("/v1/orders", serde_json::to_vec(&order).unwrap());
    assert!(signed.as_mut().now_or_never().is_none(), "the order route waits for the engine");
    node.applied().await;
    // The next poll sends the order's compact record, if the first did not. The barrier after it returns once the
    // record is in a batch.
    assert!(signed.as_mut().now_or_never().is_none(), "the order route waits for its record's answer");
    assert!(node.applied().await > before, "the order's compact record is sequenced");
    assert!(silent(&mut signed).await, "the signed refusal waits for the held batch's sync");
    node.permits.send(Verdict::Pass).unwrap();
    released(second, "the second batch is released").await;
    // The batch with the order's record is now syncing, and the reply waits for that sync too.
    node.sync_started();
    assert!(silent(&mut signed).await, "the signed refusal waits for its record's sync");
    node.permits.send(Verdict::Pass).unwrap();
    assert_eq!(answered(signed, "the signed refusal is answered").await, StatusCode::FORBIDDEN);
}

/// A dropped sequencer leaves its sync thread writing what was queued to it: the thread has not ended
/// while a sync is held, and has once the sync returns and no job is left.
#[tokio::test(flavor = "multi_thread")]
async fn the_sync_thread_ends_only_once_the_batches_queued_to_it_are_written() {
    let node = Gated::start("pipeline-sync-end");
    let reply = node.tick().await;
    node.sync_started();
    assert!(!node.sync_end.ended(), "the thread is inside a held sync");
    node.task.abort(); // as a killed node's sequencer is, with a sync in flight
    let _ = node.task.await;
    drop(reply);
    assert!(!node.sync_end.ended(), "a dropped sequencer does not end the thread while it writes");
    node.permits.send(Verdict::Pass).unwrap();
    let ended = async {
        while !node.sync_end.ended() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(Duration::from_secs(10), ended).await.expect("the thread ends once its last sync returns");
}
