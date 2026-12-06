//! The operator's bounds on a dev node, through the real publisher worker, signed admin API, TLS and
//! log, on deterministic time: a rate outside the cap is refused while one inside applies, the
//! worker leaves out what the cap refuses and signs the rest, a stress floor above level 1 is
//! refused while one at level 1 lapses after 72 hours, and a restart and a public replay reach the
//! same state. The worker and the operator sign with both halves of the operator's hybrid key, and a command with
//! the ECDSA half alone, or with an ML-DSA-65 key the log does not record, is refused as an invalid signature.

use super::*;

use engine_core::benchmark::{BenchmarkBatch, BenchmarkRate};
use engine_core::protocol::ProtocolVersion;
use engine_core::stress::STRESS_FLOOR_LAPSE_MS;
use k256::ecdsa::SigningKey;

use crate::admin::NodeApi;
use crate::test_support::{Alert, capture_alerts_and_resolutions};

/// Serves SOFR and ESTR histories to 19 October, and once `published` is set their next rates, for
/// 21 October: an outlying SOFR and an ordinary ESTR, and at 2 a SOFR that is the 6.9% the operator
/// signs for that day.
async fn publishers() -> (String, Arc<AtomicUsize>, JoinHandle<std::io::Result<()>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let published = Arc::new(AtomicUsize::new(0));
    let (sofr, estr) = (published.clone(), published.clone());
    let app = Router::new()
        .route(
            "/sofr",
            get(move || {
                let stage = sofr.load(Ordering::SeqCst);
                async move {
                    if stage == 2 {
                        "Effective Date,Rate Type,Rate (%)\n10/19/2026,SOFR,4.00\n10/21/2026,SOFR,6.90\n"
                    } else if stage == 1 {
                        "Effective Date,Rate Type,Rate (%)\n10/19/2026,SOFR,4.00\n10/21/2026,SOFR,7.50\n"
                    } else {
                        "Effective Date,Rate Type,Rate (%)\n10/19/2026,SOFR,4.00\n"
                    }
                }
            }),
        )
        .route(
            "/estr",
            get(move || {
                let later = estr.load(Ordering::SeqCst) > 0;
                async move {
                    if later {
                        "KEY,TIME_PERIOD,OBS_VALUE\nEST.B.EU000A2X2A25.WT,2026-10-19,2.00\nEST.B.EU000A2X2A25.WT,2026-10-21,2.01\n"
                    } else {
                        "KEY,TIME_PERIOD,OBS_VALUE\nEST.B.EU000A2X2A25.WT,2026-10-19,2.00\n"
                    }
                }
            }),
        );
    (url, published, tokio::spawn(async move { axum::serve(listener, app).await }))
}

/// Signs `command` as the dev operator with its next nonce, and returns the events it sequenced.
async fn signed(node: &Node, command: AdminCommand) -> Vec<Event> {
    let operator = dev_config().operator().unwrap();
    let nonce = query(node, move |engine| engine.next_request_nonce(operator.address)).await;
    let key = SigningKey::from_slice(&[0x42; 32]).unwrap();
    let request = admin::sign(&key, &operator, command, nonce, node.clock.now_ms() + 150_000);
    let api = NodeApi { url: node.url.parse().unwrap(), pin: hex::decode(&node.pin).unwrap().try_into().unwrap() };
    admin::submit(&api, &request).await.unwrap()
}

/// Submits `command` signed by the dev operator's ECDSA key alone, and then with an ML-DSA-65 key the log does not
/// record, on the operator's next nonce, and checks the node refuses each as an invalid signature, spending no nonce.
async fn refused_unless_hybrid(node: &Node, command: AdminCommand) {
    let operator = dev_config().operator().unwrap();
    assert_eq!(query(node, |engine| engine.operator().copied()).await, Some(operator), "the log records the pair");
    let nonce = query(node, move |engine| engine.next_request_nonce(operator.address)).await;
    let expires_at = node.clock.now_ms() + 150_000;
    let request = admin::sign(&SigningKey::from_slice(&[0x42; 32]).unwrap(), &operator, command, nonce, expires_at);
    let domain = engine_core::eip712::domain(operator.chain_id, operator.vault);
    let digest = engine_core::eip712::admin_hash(&domain, &request.command, nonce, expires_at);
    let stranger = crate::admin::PqKey::from_seed(&[0x99; 32]).unwrap().sign(digest).unwrap();
    let api = NodeApi { url: node.url.parse().unwrap(), pin: hex::decode(&node.pin).unwrap().try_into().unwrap() };
    for (what, pq) in [("ECDSA alone", None), ("another ML-DSA-65 key", Some(stranger))] {
        let auth = engine_core::auth::RequestAuth { pq, ..request.auth.clone() };
        let forged = engine_core::command::AdminRequest { command: request.command.clone(), auth };
        let err = format!("{:#}", admin::submit(&api, &forged).await.unwrap_err());
        assert!(err.contains("401") && err.contains("invalid signature"), "{what}: {err}");
    }
    assert_eq!(query(node, move |engine| engine.next_request_nonce(operator.address)).await, nonce);
}

async fn query<T: Send + 'static>(node: &Node, read: impl FnOnce(&Engine) -> T + Send + 'static) -> T {
    let (reply, seen) = oneshot::channel();
    let query = Box::new(move |engine: &Engine| {
        let _ = reply.send(read(engine));
    });
    node.tx.send(SeqRequest::Query(query)).await.unwrap();
    seen.await.unwrap()
}

/// The rate history holds for `benchmark` on `date`.
async fn observed(node: &Node, benchmark: &'static str, date: chrono::NaiveDate) -> Option<Fixed> {
    query(node, move |engine| engine.benchmark_history().get(benchmark).and_then(|h| h.get(&date)).copied()).await
}

/// A snapshot that signs one SOFR rate for `date`.
fn sofr_snapshot(date: chrono::NaiveDate, rate: &str) -> AdminCommand {
    AdminCommand::SetBenchmarkRates(BenchmarkBatch {
        as_of: date,
        checked: ["SOFR".to_owned(), "ESTR".to_owned()].into(),
        rates: vec![BenchmarkRate { benchmark: "SOFR".into(), effective_date: date, annual_rate: fixed(rate) }],
    })
}

/// BTC's effective stress level, and its floor.
async fn stress(node: &Node) -> (usize, usize) {
    query(node, |engine| {
        let market = &engine.markets()[&1];
        (market.stress.level, market.stress.floor)
    })
    .await
}

/// A node under the latest protocol at `at`, whose API reads `clock`.
async fn start(dir: &Path, at: Millis, clock: Arc<TestClock>) -> Node {
    Node::launch(dir, at, clock, std::convert::identity, ProtocolVersion::LATEST, &dev_config().genesis).await
}

/// The benchmarks whose `benchmark_rate_refused` episodes the lines received so far resolve, sorted.
fn resolved_refusals(lines: &mut mpsc::UnboundedReceiver<Alert>) -> Vec<String> {
    let mut benchmarks = Vec::new();
    while let Ok(line) = lines.try_recv() {
        if line["alert_resolved"] == "benchmark_rate_refused" {
            benchmarks.push(line["benchmark"].clone());
        }
    }
    benchmarks.sort();
    benchmarks
}

/// Moves the sequenced time and the API's clock to `to`.
async fn advance(node: &Node, clock: &TestClock, to: Millis) {
    clock.advance(Duration::from_millis((to - clock.now_ms()) as u64));
    node.advance(to).await;
}

#[tokio::test]
async fn dev_scenario_the_operator_is_bounded_on_benchmark_rates_and_the_stress_floor() {
    let (_alerts_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let dir = scratch_dir("operator-bounds-scenario");
    fs::create_dir_all(&dir).unwrap();
    let (publisher, published, publishers) = publishers().await;
    let cfg_path = dir.join("node.toml");
    let mut text = fs::read_to_string(crate::test_support::DEV_CONFIG).unwrap();
    text.push_str(&format!(
        r#"
[benchmarks]
interval = "1h"
timeout = "2s"
[[benchmarks.sources]]
publisher = "sofr"
endpoint = "{publisher}/sofr"
[[benchmarks.sources]]
publisher = "estr"
endpoint = "{publisher}/estr"
"#
    ));
    fs::write(&cfg_path, text).unwrap();
    let tuesday: chrono::NaiveDate = "2026-10-20".parse().unwrap();
    let wednesday: chrono::NaiveDate = "2026-10-21".parse().unwrap();
    let clock = Arc::new(TestClock::at(START));

    // 1. A fresh node owes no rollover, so it sequences before the worker's first snapshot, which then
    //    applies. The dev genesis dates its own rates today, as a benchmark's first rates, and the
    //    publishers' earlier rates are within the cap of them.
    let node = start(&dir, START, clock.clone()).await;
    assert!(node.try_submit(Command::Tick).await.is_some(), "a fresh log waits for no snapshot");
    node.sync(&cfg_path, || START).await;
    assert_eq!(observed(&node, "SOFR", tuesday).await, Some(fixed("0.04")));
    assert_eq!(resolved_refusals(&mut resolved), ["ESTR", "SOFR"], "nothing was refused");

    // 2. A day later the publisher's SOFR is 350 bps from the last applied. The worker leaves it out,
    //    raises an alert, and signs ESTR's, which applies.
    let wednesday_noon = START + 86_400_000;
    advance(&node, &clock, wednesday_noon).await;
    published.store(1, Ordering::SeqCst);
    let request = node.sync(&cfg_path, || START + 86_400_000).await;
    let AdminCommand::SetBenchmarkRates(batch) = &request.command else { panic!("a snapshot") };
    assert!(batch.rates.iter().all(|rate| rate.benchmark != "SOFR" || rate.effective_date != wednesday), "{batch:?}");
    assert_eq!(observed(&node, "SOFR", wednesday).await, None);
    assert_eq!(observed(&node, "ESTR", wednesday).await, Some(fixed("0.0201")));
    let mut refused = Vec::new();
    while let Ok(alert) = alerts.try_recv() {
        if alert["alert"] == "benchmark_rate_refused" {
            refused.push((alert["benchmark"].clone(), alert["level"].clone()));
        }
    }
    assert_eq!(refused, [("SOFR".to_owned(), "WARN".to_owned())]);
    // Only the benchmark inside the cap is reported as resolved, under the alert's own `benchmark`.
    assert_eq!(resolved_refusals(&mut resolved), ["ESTR"]);

    // 3. The operator signing that rate itself is refused, and a rate inside the cap applies.
    let events = signed(&node, sofr_snapshot(wednesday, "0.075")).await;
    assert!(
        matches!(events.last(), Some(Event::AdminRejected { reason }) if reason.contains("moves more than 300 bps a day")),
        "{events:?}"
    );
    assert_eq!(observed(&node, "SOFR", wednesday).await, None);
    let events = signed(&node, sofr_snapshot(wednesday, "0.069")).await;
    assert_eq!(events.last(), Some(&Event::AdminApplied));
    assert_eq!(observed(&node, "SOFR", wednesday).await, Some(fixed("0.069")));

    // 3b. The publisher revises SOFR to the rate the operator signed, so the cap admits it again: the
    //     worker's next snapshot ends the SOFR episode, with the `benchmark` its alert carried, and
    //     the publisher then goes back to its outlier for the restart below.
    published.store(2, Ordering::SeqCst);
    node.sync(&cfg_path, || START + 86_400_000).await;
    assert_eq!(resolved_refusals(&mut resolved), ["ESTR", "SOFR"]);
    assert!(alerts.try_recv().is_err(), "nothing is refused any more");
    published.store(1, Ordering::SeqCst);

    // 4. A floor at level 2 is refused, for a market and for all of them; one at level 1 applies, signed with both
    //    halves, and with one half alone it is an invalid signature.
    let floor = |market, level| AdminCommand::SetStressFloor { market, level };
    refused_unless_hybrid(&node, floor(Some(1), 1)).await;
    let top = dev_config().genesis.params.stress_levels.len() - 1;
    assert!(top >= 2, "the dev config has a level above the operator's");
    for market in [Some(1), None] {
        let events = signed(&node, floor(market, 2)).await;
        assert_eq!(
            events.last(),
            Some(&Event::AdminRejected { reason: "the operator's stress floor is at most level 1".into() })
        );
    }
    assert_eq!(stress(&node).await, (0, 0));
    assert_eq!(signed(&node, floor(Some(1), 1)).await.last(), Some(&Event::AdminApplied));
    assert_eq!(stress(&node).await, (1, 1));
    let set = node.clock.now_ms();

    // 5. A millisecond before its 72 hours the floor still holds, across a restart, and the restarted
    //    worker's snapshot still leaves out what the cap refuses.
    let held = set + STRESS_FLOOR_LAPSE_MS - 1;
    advance(&node, &clock, held).await;
    node.sync(&cfg_path, move || held).await;
    node.submit(Command::Tick).await;
    assert_eq!(stress(&node).await, (1, 1));
    node.stop().await;
    let node = start(&dir, held, clock.clone()).await;
    node.sync(&cfg_path, move || held).await;
    assert_eq!(stress(&node).await, (1, 1), "the floor's time survives a restart");
    assert_eq!(observed(&node, "SOFR", wednesday).await, Some(fixed("0.069")));

    // 6. At its 72 hours it lapses to the automatic level, on the sequencer's stamp.
    let lapsed = set + STRESS_FLOOR_LAPSE_MS;
    advance(&node, &clock, lapsed).await;
    let events = node.submit(Command::Tick).await;
    assert!(events.contains(&Event::StressChanged { market: 1, level: 0 }), "{events:?}");
    assert_eq!(stress(&node).await, (0, 0));
    let history = query(&node, |engine| engine.benchmark_history().clone()).await;
    let market = query(&node, |engine| serde_json::to_value(&engine.markets()[&1].stress).unwrap()).await;
    node.stop().await;
    publishers.abort();

    // 7. A restart and a public replay reach the same state.
    let node = start(&dir, lapsed, clock.clone()).await;
    assert_eq!(query(&node, |engine| engine.benchmark_history().clone()).await, history);
    assert_eq!(query(&node, |engine| serde_json::to_value(&engine.markets()[&1].stress).unwrap()).await, market);
    node.stop().await;
    let entries = log_entries(&dir);
    let signed_admin = entries.iter().filter_map(|entry| match entry {
        crate::log::LogEntry::Command(command) => match &command.sequenced.cmd {
            Command::SignedAdmin(request) => Some(request.auth.pq.is_some()),
            _ => None,
        },
        _ => None,
    });
    assert!(signed_admin.into_iter().all(|hybrid| hybrid), "every signed command carries both halves");
    let replayed = replay(&entries).unwrap();
    assert_eq!(replayed.engine.operator().copied(), Some(dev_config().operator().unwrap()));
    assert_eq!(*replayed.engine.benchmark_history(), history);
    assert_eq!(serde_json::to_value(&replayed.engine.markets()[&1].stress).unwrap(), market);
}

/// The worker's alert reaches its webhook through `admin::run`, the real entry point, whose global
/// subscriber takes a process of its own: this test re-runs itself as that process.
#[tokio::test]
async fn the_workers_refused_rate_alert_reaches_its_webhook() {
    const CHILD: &str = "ENGINE_BENCHMARK_WORKER_ALERT_CHILD";
    const TEST: &str = "api::benchmark_tests::operator_bounds::the_workers_refused_rate_alert_reaches_its_webhook";
    if let Some(args) = std::env::var_os(CHILD) {
        let args: Vec<String> = serde_json::from_str(args.to_str().unwrap()).unwrap();
        let args = Cli::try_parse_from(args).unwrap().args;
        admin::run(args, crate::test_support::dev_operator_env()).await.unwrap();
        return;
    }
    let dir = scratch_dir("operator-bounds-worker-alert");
    fs::create_dir_all(&dir).unwrap();
    // Dated today against the real clock the child's worker reads, and so different from the rate
    // the dev genesis applied for today.
    let now = crate::clock::now_ms();
    let today = chrono::DateTime::from_timestamp_millis(now).unwrap().date_naive();
    let sofr = format!("Effective Date,Rate Type,Rate (%)\n{},SOFR,7.50\n", today.format("%m/%d/%Y"));
    let estr = format!("KEY,TIME_PERIOD,OBS_VALUE\nEST.B.EU000A2X2A25.WT,{today},2.00\n");
    let (pages_tx, mut pages) = mpsc::unbounded_channel::<String>();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stand_in = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/sofr", get(move || std::future::ready(sofr.clone())))
        .route("/estr", get(move || std::future::ready(estr.clone())))
        .route(
            "/warning",
            axum::routing::post(move |body: String| {
                let _ = pages_tx.send(body);
                std::future::ready(StatusCode::OK)
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });

    let cfg_path = dir.join("node.toml");
    let text = fs::read_to_string(crate::test_support::DEV_CONFIG).unwrap();
    let mut text = text.replace("data/dev", &dir.display().to_string());
    text.push_str(&format!(
        r#"
[alerts.warning]
url_env = "ENGINE_TEST_WARNING_URL"

[benchmarks]
interval = "1h"
timeout = "2s"
[[benchmarks.sources]]
publisher = "sofr"
endpoint = "{stand_in}/sofr"
[[benchmarks.sources]]
publisher = "estr"
endpoint = "{stand_in}/estr"
"#
    ));
    fs::write(&cfg_path, text).unwrap();
    let node = start(&dir, now, Arc::new(TestClock::at(now))).await;

    let args = serde_json::to_string(&[
        "engine",
        "--config",
        cfg_path.to_str().unwrap(),
        "--node",
        &node.url,
        "--pin",
        &node.pin,
        "sync-benchmarks",
    ])
    .unwrap();
    let child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(CHILD, args)
        .env("ENGINE_TEST_WARNING_URL", format!("{stand_in}/warning"))
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(120), child).await.expect("the worker finishes").unwrap();
    assert!(
        output.status.success(),
        "the worker failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let page = pages.try_recv().expect("the alert reached the webhook");
    assert!(page.contains("benchmark_rate_refused") && page.contains("SOFR"), "{page}");
    node.stop().await;
    server.abort();
    // The refused rate did not stop the snapshot, which applied without it.
    let applied = log_entries(&dir).into_iter().any(|entry| match entry {
        LogEntry::Command(command) => {
            matches!(&command.sequenced.cmd, Command::SignedAdmin(request) if request.command.is_benchmark_snapshot())
                && command.events.as_deref().is_some_and(|events| events.contains(&Event::AdminApplied))
        }
        _ => false,
    });
    assert!(applied, "the worker's snapshot applied");
}
