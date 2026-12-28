//! The production node template. Assembled as the deploy runbook says, with the benchmark
//! publishers and the production genesis, it loads and validates as a node config, and it holds what
//! a production build requires of one, two TLS sources for every launch market but the futures and FX
//! markets (Massive alone, by the owner's decisions of 2026-11-20 and 2026-12-17) and the shares
//! (Alpaca alone, by the owner's decision of 2026-12-28) included. Every placeholder carries a marker,
//! so none is mistaken for a value. Its signed stream heartbeats, each an ML-DSA chain point, come
//! within a frame verifier's budget.

use std::fs;
use std::path::Path;

use engine_node::NodeConfig;
use engine_node::config::Venue;

#[path = "common/production_config.rs"]
mod production_config;

/// Keys the template marks whatever their value: the host's product names, which a deployment confirms
/// from its own host and then sets without a marker.
const TEMPLATE_KEYS: [&str; 2] = ["processor = ", "product_name = "];
const TEMPLATE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ops/runbooks/production-node.toml");
const PUBLISHERS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/benchmark-publishers.toml");
const GENESIS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/production-genesis.toml");

fn template() -> String {
    fs::read_to_string(TEMPLATE).unwrap()
}

/// `cat template publishers genesis`, written to a file named for `test` and loaded by the node's loader.
fn assembled(test: &str) -> NodeConfig {
    let text = [TEMPLATE, PUBLISHERS, GENESIS].map(|path| fs::read_to_string(path).unwrap()).concat();
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("production-node-template-{test}.toml"));
    fs::write(&path, text).unwrap();
    NodeConfig::load(&path).unwrap()
}

#[test]
fn the_template_with_the_production_genesis_loads_as_a_node_config() {
    let cfg = assembled("loads");
    assert_eq!(cfg.custody.chain_id, 42_161, "Arbitrum One");
    assert!(cfg.benchmarks.is_some(), "the publishers' section is part of the assembled config");
    assert!(cfg.genesis.markets.len() > 30, "the production genesis is in place");
}

/// Every heartbeat is an ML-DSA chain point, so the template's interval is within what a client that
/// does not know it waits for one: the config load refuses a longer one.
#[test]
fn the_template_heartbeats_within_a_frame_verifiers_budget() {
    let interval = assembled("heartbeat").api.heartbeat_interval;
    assert!(interval <= std::time::Duration::from_millis(engine_wire::MAX_HEARTBEAT_INTERVAL_MS), "{interval:?}");
}

#[test]
fn the_template_holds_what_a_production_build_requires() {
    production_config::assert_holds_what_a_production_build_requires(
        &assembled("production"),
        &template(),
        production_config::SNP_FLOOR,
    );
}

/// The template takes a recovery cache every five minutes of sequenced time: a restart replays at most
/// about that much flow past the newest one (`sequencer::recovery_scale`). Its enclave address is
/// pinned in a release after the first, which created the key and leaves `[snapshots]` out.
#[test]
fn the_template_takes_a_recovery_cache_every_five_minutes() {
    let cfg = assembled("snapshots");
    let snapshots = cfg.snapshots.as_ref().expect("[snapshots]");
    assert_eq!(snapshots.interval, std::time::Duration::from_secs(300));
    assert!(snapshots.dir.starts_with("/data"), "the image's one writable disk");
    assert!(snapshots.trusted_signers.is_empty(), "a placeholder: a release pins the key a first one created");
}

/// The owner's decision of 2026-12-28: the US shares price from Alpaca's consolidated feed alone at
/// `min_sources = 1`, since Massive's stocks feed refuses the launch key, so the template has no Massive
/// stocks connection.
#[test]
fn the_share_markets_price_from_alpacas_consolidated_feed_alone_by_the_decision_of_2026_12_28() {
    let mut cfg = assembled("shares");
    let venues = cfg.feeds.venues.as_ref().expect("[feeds.venues]");
    assert!(venues.connections.iter().all(|conn| !conn.url.ends_with("/stocks")), "no Massive stocks connection");
    let alpaca = venues.connections.iter().find(|conn| conn.venue == Venue::Alpaca).expect("an Alpaca connection");
    assert_eq!(alpaca.url, "wss://stream.data.alpaca.markets/v2/sip");
    let pair = alpaca.key_pair.as_ref().expect("Alpaca's key pair");
    assert_eq!(
        (pair.key_id_secret.as_ref().unwrap().to_string(), pair.secret_key_secret.as_ref().unwrap().to_string()),
        ("alpaca_key_id".into(), "alpaca_secret_key".into())
    );
    // Each share market, by its genesis symbol, on Alpaca's connection alone, needing that one source.
    let shares: Vec<(u32, String)> =
        cfg.genesis.markets.iter().filter(|m| (40..=59).contains(&m.id)).map(|m| (m.id, m.symbol.clone())).collect();
    assert_eq!(shares.len(), 20);
    for market in cfg.genesis.markets.iter().filter(|m| (40..=59).contains(&m.id)) {
        assert_eq!(market.price_rules.min_sources, 1, "market {}", market.id);
    }
    // The shares' knock-out markets are named by no feed: the engine prices them from the shares' quotes.
    let quoted: Vec<(u32, String)> =
        alpaca.symbols.iter().filter(|s| s.market > 39).map(|s| (s.market, s.symbol.clone())).collect();
    assert_eq!(quoted, shares);
    let elsewhere = venues.connections.iter().filter(|conn| conn.venue != Venue::Alpaca);
    assert!(elsewhere.flat_map(|conn| &conn.symbols).all(|s| s.market < 40), "no other connection quotes a share");

    // Without Alpaca, every share market has no source, short of the 1 it needs, and every other market keeps its own.
    cfg.feeds.venues.as_mut().unwrap().connections.retain(|conn| conn.venue != Venue::Alpaca);
    let err = cfg.refuse_unmet_min_sources(true).unwrap_err().to_string();
    for short in 40..=59 {
        assert!(err.contains(&format!("market {short} (")), "market {short}: {err}");
    }
    assert!(err.contains("market 40 (AAPL) has no venue of 1"), "{err}");
    for met in [1, 2, 3, 10, 11, 12, 13, 20, 21, 22, 25, 30, 31, 32] {
        assert!(!err.contains(&format!("market {met} (")), "market {met}: {err}");
    }
    // The Eurex and ICE markets are not in the launch genesis (#673).
    for deferred in [23, 24, 33] {
        assert!(!err.contains(&format!("market {deferred} (")), "market {deferred}: {err}");
    }
}

/// The owner's decision of 2026-11-20: the CME-traded futures markets price from Massive's futures
/// feed alone at `min_sources = 1`, so the template has no CME Group connection or OAuth secret.
#[test]
fn the_futures_markets_price_from_massive_alone_by_the_decision_of_2026_11_20() {
    const FUTURES: [u32; 7] = [20, 21, 22, 25, 30, 31, 32];
    let mut cfg = assembled("futures");
    let venues = cfg.feeds.venues.as_ref().expect("[feeds.venues]");
    assert!(venues.connections.iter().all(|conn| conn.venue != Venue::Cme), "no CME Group connection");
    assert!(venues.connections.iter().all(|conn| conn.oauth.is_none()), "no connection logs in with OAuth credentials");
    let futures =
        venues.connections.iter().find(|conn| conn.url == "wss://socket.massive.com/futures").expect("futures");
    for id in FUTURES {
        let market = cfg.genesis.markets.iter().find(|m| m.id == id).expect("a futures market");
        assert_eq!(market.price_rules.min_sources, 1, "market {id}");
        let quoted = futures.symbols.iter().filter(|s| s.market == id).count();
        // Every contract in force at the cutoff or after is quoted; those a later one replaced before it serve only the
        // price history.
        let cutoff = cfg.feeds.venues.as_ref().and_then(|v| v.quoted_from).expect("quoted_from");
        let in_force = market.contracts.iter().rposition(|c| c.from <= cutoff).unwrap_or(0);
        assert!(quoted >= market.contracts.len() - in_force, "market {id} quotes every contract in force or after");
    }
    // Dropping Massive's futures connection leaves every one of them with no source, short of the 1 they need.
    cfg.feeds.venues.as_mut().unwrap().connections.retain(|conn| conn.url != "wss://socket.massive.com/futures");
    let err = cfg.refuse_unmet_min_sources(true).unwrap_err().to_string();
    for id in FUTURES {
        assert!(err.contains(&format!("market {id} (")), "market {id}: {err}");
    }
}

/// The owner's decision of 2026-12-17: the four FX markets price from Massive's forex feed alone at
/// `min_sources = 1`, so the template has no TraderMade connection or key.
#[test]
fn the_fx_markets_price_from_massive_alone_by_the_decision_of_2026_12_17() {
    const FX: [u32; 4] = [10, 11, 12, 13];
    let mut cfg = assembled("fx");
    let venues = cfg.feeds.venues.as_ref().expect("[feeds.venues]");
    assert!(venues.connections.iter().all(|conn| conn.venue != Venue::Tradermade), "no TraderMade connection");
    assert!(!template().contains("tradermade_api_key"), "no TraderMade key is delivered");
    let forex = venues.connections.iter().find(|conn| conn.url == "wss://socket.massive.com/forex").expect("forex");
    for id in FX {
        let market = cfg.genesis.markets.iter().find(|m| m.id == id).expect("an FX market");
        assert_eq!(market.price_rules.min_sources, 1, "market {id}");
        assert_eq!(forex.symbols.iter().filter(|s| s.market == id).count(), 1, "market {id} is quoted on Massive");
    }
    // Dropping Massive's forex connection leaves each with no source, short of the 1 they need.
    cfg.feeds.venues.as_mut().unwrap().connections.retain(|conn| conn.url != "wss://socket.massive.com/forex");
    let err = cfg.refuse_unmet_min_sources(true).unwrap_err().to_string();
    for id in FX {
        assert!(err.contains(&format!("market {id} (")), "market {id}: {err}");
    }
}

#[test]
fn every_placeholder_is_marked_and_no_marker_is_a_standalone_comment() {
    let placeholders = [production_config::PLACEHOLDER_VALUES.as_slice(), &TEMPLATE_KEYS].concat();
    assert_eq!(production_config::unmarked_placeholders(&template(), &placeholders), Vec::<String>::new());
    assert_eq!(production_config::unlisted_placeholders(&template()), Vec::<String>::new());
}

/// The log is a mount point of its own volume: no store the production build keeps off the log's device is a path
/// inside the log directory (which would put it on that volume), and the template says so.
#[test]
fn the_template_keeps_the_log_on_a_volume_of_its_own() {
    let cfg = assembled("log-volume");
    let log = &cfg.node.log_dir;
    let snapshots = cfg.snapshots.as_ref().map(|s| &s.dir);
    let daily = cfg.daily_snapshots.as_ref().map(|s| &s.dir);
    for dir in [Some(&cfg.history.dir), snapshots, daily].into_iter().flatten() {
        assert!(!dir.starts_with(log) && !log.starts_with(dir), "{} is not apart from the log", dir.display());
    }
    assert!(template().contains("a mount point of its own"), "the template states the layout");
}
