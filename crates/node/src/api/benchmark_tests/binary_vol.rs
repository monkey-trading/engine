//! The binary options volatility worker (`engine admin sync-binary-vol --watch`) against a loopback stand-in for its
//! source and a node on the latest protocol: a level read and signed, a reading past the steps clamped to what a set
//! may take, a reading that cannot be real never signed, a failing source paged and resolved, and a restarted worker
//! resuming from the level the node holds.

use super::*;

use std::sync::atomic::{AtomicBool, AtomicI64};

use engine_core::protocol::ProtocolVersion;

use crate::alerts::{AlertLine, capture_until_dropped};
use crate::test_support::sources_of;

/// What the stand-in source serves: the index in hundredths of a volatility point, and whether it fails.
struct Source {
    points: AtomicI64,
    failing: AtomicBool,
    clock: Arc<TestClock>,
}

async fn source_server(source: Arc<Source>) -> (String, JoinHandle<std::io::Result<()>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/vol", listener.local_addr().unwrap());
    let handler = |axum::extract::State(source): axum::extract::State<Arc<Source>>| async move {
        if source.failing.load(Ordering::SeqCst) {
            return (StatusCode::SERVICE_UNAVAILABLE, "down".to_owned());
        }
        let at = source.clock.now_ms() / 60_000 * 60_000;
        let close = source.points.load(Ordering::SeqCst) as f64 / 100.0;
        (StatusCode::OK, format!(r#"{{"result":{{"data":[[{at},1,1,1,{close}]]}}}}"#))
    };
    let app = Router::new().route("/vol", get(handler)).with_state(source);
    (url, tokio::spawn(async move { axum::serve(listener, app).await }))
}

/// The level in force on BTC-USD and when it was set.
async fn level(node: &Node) -> Option<(i64, Millis)> {
    let (reply, seen) = oneshot::channel();
    let query = SeqRequest::Query(Box::new(move |engine| {
        let _ = reply.send(engine.binary_vol(1).map(|level| (level.level_bps, level.set_at_ms)));
    }));
    node.tx.send(query).await.unwrap();
    seen.await.unwrap()
}

/// Waits for `want` of the node's level, within 10 s.
async fn until(node: &Node, what: &str, want: impl Fn(Option<(i64, Millis)>) -> bool) -> (i64, Millis) {
    let found = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let held = level(node).await;
            if want(held) {
                return held.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    found.unwrap_or_else(|_| panic!("the level never reached: {what}"))
}

/// The alert keys queued from now until `want` is among them, within 60 s: the event itself, not a count of the
/// worker's passes, which a loaded runner stretches.
async fn alerted(alerts: &mut crate::alerts::Router, want: &str) -> Vec<String> {
    let mut seen = Vec::new();
    let found = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            seen.extend(keys(&alerts.take()));
            if seen.iter().any(|key| key == want) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(found.is_ok(), "no {want} among {seen:?}");
    seen
}

/// Moves the node's time to `to` and sequences a tick, so the engine's own time is there for the worker to read.
async fn later(node: &Node, to: Millis) {
    node.advance(to).await;
    node.submit(Command::Tick).await;
}

fn worker(config: &Path, node: &Node) -> JoinHandle<anyhow::Result<engine_core::command::AdminRequest>> {
    let args = Cli::try_parse_from([
        "engine",
        "--config",
        config.to_str().unwrap(),
        "--node",
        &node.url,
        "--pin",
        &node.pin,
        "sync-binary-vol",
        "--watch",
    ])
    .unwrap()
    .args;
    let clock = node.clock.clone();
    tokio::spawn(admin::run_with_clock(args, crate::test_support::dev_operator_env(), move || clock.now_ms()))
}

fn keys(lines: &[AlertLine]) -> Vec<String> {
    lines
        .iter()
        .map(|line| format!("{}{}", line.key(), if line.severity.is_none() { " resolved" } else { "" }))
        .collect()
}

#[tokio::test]
async fn dev_scenario_binary_vol_worker_keeps_the_level_inside_what_a_set_may_take_and_pages_when_it_cannot() {
    let (_guard, mut alerts) = capture_until_dropped();
    let dir = scratch_dir("binary-vol-worker");
    fs::create_dir_all(&dir).unwrap();
    let genesis = crate::test_support::dev_config_with_binaries().genesis;
    let clock = Arc::new(TestClock::at(START));
    let node = Node::launch(&dir, START, clock, std::convert::identity, ProtocolVersion::LATEST, &genesis).await;
    node.submit(Command::Prices {
        market: 1,
        quotes: sources_of(1)
            .into_iter()
            .map(|s| SourceQuote { source: s.into(), mid: fixed("100000"), ts: START, contract: None })
            .collect(),
    })
    .await;
    let source =
        Arc::new(Source { points: AtomicI64::new(4500), failing: AtomicBool::new(false), clock: node.clock.clone() });
    let (endpoint, server) = source_server(source.clone()).await;
    let config = dir.join("node.toml");
    let mut text = fs::read_to_string(crate::test_support::DEV_CONFIG).unwrap();
    text.push_str(&format!(
        "\n[binary_vol]\nsource = \"{endpoint}\"\ninterval = \"100ms\"\ntimeout = \"2s\"\n\
         [[binary_vol.underlyings]]\nmarket = 1\ncurrency = \"BTC\"\n"
    ));
    fs::write(&config, text).unwrap();

    // A level read from the source is signed and sequenced, and lists the ladders.
    let first = worker(&config, &node);
    let (bps, set_at) = until(&node, "4500", |held| held.is_some_and(|(bps, _)| bps == 4500)).await;
    assert_eq!((bps, set_at), (4500, START));

    // A reading far past the steps a set may take is clamped to them, and never set in one jump.
    later(&node, START + 10_000).await;
    source.points.store(5600, Ordering::SeqCst);
    let (bps, _) = until(&node, "a clamped step", |held| held.is_some_and(|(bps, _)| bps > 4500)).await;
    assert!(bps <= 4575, "no more than the minute's step: {bps}");

    // A reading beyond what a live level can have moved to is signed by nobody, and pages.
    later(&node, START + 20_000).await;
    let held = level(&node).await.unwrap();
    source.points.store(9900, Ordering::SeqCst);
    alerted(&mut alerts, "binary_vol_source_implausible{market=1}").await;
    assert_eq!(level(&node).await, Some(held), "an implausible reading is never signed");

    // A failing source pages, and the worker keeps retrying until it answers again.
    source.failing.store(true, Ordering::SeqCst);
    alerted(&mut alerts, "binary_vol_sync_failed{market=1}").await;
    source.points.store(4600, Ordering::SeqCst);
    source.failing.store(false, Ordering::SeqCst);
    later(&node, START + 30_000).await;
    until(&node, "a set after the source returns", |held| held.is_some_and(|(_, at)| at >= START + 30_000)).await;
    alerted(&mut alerts, "binary_vol_sync_failed{market=1} resolved").await;

    // A restarted worker keeps no state of its own: it resumes from the level and time the node holds.
    first.abort();
    let _ = first.await;
    later(&node, START + 100_000).await;
    source.points.store(4560, Ordering::SeqCst);
    let second = worker(&config, &node);
    let (bps, at) =
        until(&node, "a set by the restarted worker", |held| held.is_some_and(|(_, at)| at >= START + 100_000)).await;
    assert_eq!((bps, at), (4560, START + 100_000));
    second.abort();
    let _ = second.await;
    server.abort();
    node.stop().await;

    // Every set the worker signed is on the public log and applied, none inside five seconds of the last.
    let entries = log_entries(&dir);
    let sets: Vec<_> = entries
        .iter()
        .filter_map(|entry| {
            let LogEntry::Command(command) = entry else { return None };
            let Command::SignedAdmin(request) = &command.sequenced.cmd else { return None };
            let AdminCommand::SetBinaryVol(change) = &request.command else { return None };
            assert!(command.events.as_ref().unwrap().contains(&Event::AdminApplied), "{change:?}");
            Some((command.sequenced.ts, change.level_bps))
        })
        .collect();
    assert!(sets.len() >= 4, "{sets:?}");
    assert!(sets.windows(2).all(|pair| pair[1].0 - pair[0].0 >= 5_000), "{sets:?}");
}
