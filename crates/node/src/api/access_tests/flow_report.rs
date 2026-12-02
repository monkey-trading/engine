//! The flow report's dev scenario (`scripts/dev-flow-report.sh`): a dev node writes flow in two markets before and
//! after a piece's publication on deterministic time, with the index set at each horizon, and `engine flow-report`
//! over its log, from its directory and from its archive's URL, reproduces the markouts worked out by hand, a
//! baseline from before the piece, and nothing about who traded.

use clap::Parser;
use engine_core::types::MarketId;
use tokio::net::TcpListener;

use super::spreads::{fill_event, fund, price};
use super::*;
use crate::clock::Clock;
use crate::flow_report::FlowReportArgs;

const BTC: MarketId = 1;
const ETH: MarketId = 2;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    args: FlowReportArgs,
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_flow_report_marks_a_pieces_fills_against_a_baseline() {
    let node = Node::start("flow-report-dev-scenario", true).await;
    let (a, b) = (key(0x91), key(0x92));
    for client in [&a, &b] {
        node.onboard(client).await;
        fund(&node, client, 1_000_000).await;
    }

    println!("==> 1. before the piece, A buys 1 BTC at 100000, and the index stands at 100100, 100200 and 100500");
    println!("       at 5 seconds, 1 hour and 1 day");
    price(&node, BTC, "100000").await;
    fill_event(&node, &a, BTC, Side::Buy, "1", "100000").await;
    let mut now = 0;
    for (at, mid) in [(5_000, "100100"), (3_600_000, "100200"), (86_400_000, "100500")] {
        now = step(&node, now, at).await;
        price(&node, BTC, mid).await;
    }

    println!("==> 2. the piece is published, and after it B buys 1 BTC at 100000, 100050, 99900 and 101000 on, and A");
    println!("       sells 100 ETH at 2000, 1990, 2020 and 2000 on");
    let _ = step(&node, 0, 60_000).await;
    let published = node.clock.now_ms();
    let flow = [
        (10_000, BTC, "100000", Some((Side::Buy, "1", &b))),
        (15_000, BTC, "100050", None),
        (20_000, ETH, "2000", Some((Side::Sell, "100", &a))),
        (25_000, ETH, "1990", None),
        (3_610_000, BTC, "99900", None),
        (3_620_000, ETH, "2020", None),
        (86_410_000, BTC, "101000", None),
        (86_420_000, ETH, "2000", None),
    ];
    let mut now = 0;
    for (at, market, mid, trade) in flow {
        now = step(&node, now, at).await;
        price(&node, market, mid).await;
        if let Some((side, qty, client)) = trade {
            fill_event(&node, client, market, side, qty, mid).await;
        }
    }
    // The log is read through its completed segments from a URL: tick until the last price is in one.
    let last = node.state.query(|engine| engine.last_seq().unwrap()).await.unwrap();
    while node.state.manifest.borrow().segments.last().is_none_or(|segment| segment.last_seq < last) {
        node.state.submit(Command::Tick).await.unwrap();
    }

    println!("==> 3. engine flow-report over the log's directory gives the hand-worked markouts and baseline");
    let (dir, out) = (node.dir.clone(), scratch_dir("flow-report-scenario-out"));
    std::fs::create_dir_all(&out).unwrap();
    let legs = ["BTC-USD:buy", "ETH-USD:sell", "ETH-USD:buy"];
    let from_dir = flow_report(&dir.display().to_string(), published, &legs, &out.join("dir.json")).await;
    check(&from_dir, published);
    println!("    BTC buy: baseline +10 +20 +50 bps; after +5 -10 +100 bps; ETH sell: after +50 -100 0 bps");

    println!("==> 4. from the node's archive URL, the log reads as from its directory");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = router(node.state.clone()).into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let from_url = flow_report(&url, published, &legs, &out.join("url.json")).await;
    assert_eq!(from_url["legs"], from_dir["legs"]);
    println!("    the same legs from {url}");

    println!("==> 5. the report names no account, and a second run refuses to overwrite it");
    let text = std::fs::read_to_string(out.join("dir.json")).unwrap().to_lowercase();
    for client in [&a, &b] {
        let address = eip712::address(client.verifying_key());
        assert!(!text.contains(&hex::encode(address.0)), "the report names {address}");
    }
    let again = flow_report_run(&dir.display().to_string(), published, &legs, &out.join("dir.json")).await;
    assert!(format!("{:#}", again.unwrap_err()).contains("must not exist yet"));
    println!("PASS: the report holds the hand-worked markouts and no account");
}

/// Moves time on to `at` ms after `from`, and returns `at`.
async fn step(node: &Node, from: u64, at: u64) -> u64 {
    node.move_time(at - from).await;
    node.source.lock().unwrap().observed_at = node.clock.now_ms();
    at
}

/// Runs `engine flow-report` on `log` as the command line does, and reads its report.
async fn flow_report(log: &str, published: i64, legs: &[&str], out: &std::path::Path) -> Value {
    flow_report_run(log, published, legs, out).await.unwrap();
    serde_json::from_slice(&std::fs::read(out).unwrap()).unwrap()
}

async fn flow_report_run(log: &str, published: i64, legs: &[&str], out: &std::path::Path) -> anyhow::Result<()> {
    let mut argv: Vec<String> =
        ["flow-report", "--log", log, "--published", &published.to_string(), "--out", &out.display().to_string()]
            .map(str::to_owned)
            .into();
    argv.extend(legs.iter().flat_map(|leg| ["--leg".to_owned(), (*leg).to_owned()]));
    let args = Cli::try_parse_from(argv).unwrap().args;
    // The reader downloads a URL on a runtime of its own.
    tokio::task::spawn_blocking(move || crate::flow_report::run(args)).await.unwrap()
}

/// The report's figures against the ones worked out by hand.
fn check(report: &Value, published: i64) {
    assert_eq!(report["published_ms"], published);
    let [btc, ethsell, ethbuy] = &report["legs"].as_array().unwrap()[..] else { panic!("{report}") };
    let marks = |fill: &Value| ["5s", "1h", "1d"].map(|h| fill["markout_bps"][h]["bps"].as_str().unwrap().to_owned());
    // BTC buys: A's before publication, B's after.
    assert_eq!((btc["baseline"]["fill_count"].clone(), btc["after"]["fill_count"].clone()), (json!(1), json!(1)));
    let baseline = &btc["baseline"]["markout_bps"];
    assert_eq!(
        [&baseline["5s"], &baseline["1h"], &baseline["1d"]].map(|m| m["mean_bps"].clone()),
        [json!("10"), json!("20"), json!("50")]
    );
    assert_eq!(marks(&btc["after"]["fills"][0]), ["5", "-10", "100"]);
    // ETH sells: A's after publication; a short gains as the index falls.
    assert_eq!(
        (ethsell["baseline"]["fill_count"].clone(), ethsell["after"]["fill_count"].clone()),
        (json!(0), json!(1))
    );
    assert_eq!(marks(&ethsell["after"]["fills"][0]), ["50", "-100", "0"]);
    assert_eq!(ethsell["after"]["fills"][0]["increases"], true);
    // No ETH buy in either span.
    assert_eq!((ethbuy["baseline"]["fill_count"].clone(), ethbuy["after"]["fill_count"].clone()), (json!(0), json!(0)));
    assert_eq!(report["engine_toxicity_horizon_ms"], dev_config().genesis.params.toxicity.horizon_ms);
}
