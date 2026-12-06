//! Loading the config and the checks it must pass.

use super::*;

mod genesis;
mod registry;

use engine_core::types::MarketId;

use crate::test_support::{ANVIL_CONFIG as ANVIL, DEV_CONFIG as DEV, own_operator_key};

use crate::config::telemetry_tests::CRITICAL_ROUTE;

#[test]
fn the_committed_dev_config_loads() {
    let cfg = NodeConfig::load(Path::new(DEV)).unwrap();
    assert_eq!(cfg.node.tick, Duration::from_millis(250));
    assert!(!cfg.genesis.markets.is_empty());
    assert!(!cfg.operator.rotation_enabled);
    assert_eq!((cfg.api.per_ip.per_second.get(), cfg.api.per_ip.burst.get()), (50, 100));
}

#[test]
fn a_mistyped_key_fails_the_boot() {
    let text = std::fs::read_to_string(DEV).unwrap().replace("checkpoint_every", "checkpoint_evry");
    assert!(toml::from_str::<NodeConfig>(&text).is_err());
    let text = std::fs::read_to_string(DEV).unwrap().replace("house_cap_bps", "house_capp_bps");
    assert!(toml::from_str::<NodeConfig>(&text).is_err());
}

#[test]
fn a_zero_segment_size_is_refused() {
    let text = std::fs::read_to_string(DEV).unwrap().replace("segment_commands = 1000", "segment_commands = 0");
    let cfg: NodeConfig = toml::from_str(&text).unwrap();
    assert!(cfg.validate().is_err());
}

#[test]
fn unsigned_requests_need_the_mock_tee_and_mock_custody() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let tee = dev.replace("provider = \"mock\" # \"configfs_tsm\"", "provider = \"configfs_tsm\" #")
        + crate::test_support::TEST_CPU_MODEL;
    let anvil = std::fs::read_to_string(ANVIL).unwrap();
    let custody = anvil.replace("auth = \"eip712\"", "auth = \"none\"");
    for (text, source) in [(&tee, &dev), (&custody, &anvil)] {
        assert_ne!(text, source, "the replacement must change the config");
        let cfg: NodeConfig = toml::from_str(text).unwrap();
        let err = cfg.validate().unwrap_err();
        assert!(err.to_string().contains("node.auth = \"none\""), "{err:#}");
        let route = if text.contains("\n[alerts.critical]") { "" } else { CRITICAL_ROUTE };
        let signed = format!("{}{route}", text.replace("auth = \"none\"", "auth = \"eip712\""));
        let mut signed: NodeConfig = toml::from_str(&signed).unwrap();
        // Real attestation also refuses the dev configs' published operator key.
        signed.operator.public_key = own_operator_key();
        signed.tee.use_published_mock_key = false;
        signed.validate().unwrap();
    }
}

#[test]
fn log_heads_need_checkpoints_a_distinct_relayer_and_a_real_contract() {
    const CHECKPOINTS: &str = "\n[checkpoints]\nrpc_url = \"http://127.0.0.1:8545\"\
        \nrelayer = \"0x70997970C51812dc3A010C7d01b50e0d17dc79C8\"\nretry_interval = \"5s\"\n\
        rpc_timeout = \"5s\"";
    const OTHER_RELAYER: &str = "0x3C44CdDdB6a900fa2b585dd299e03d12FA4293BC";
    let anvil = std::fs::read_to_string(ANVIL).unwrap();
    let heads = |contract: &str, relayer: &str| {
        format!("\n[log_heads]\ncontract = \"{contract}\"\nrelayer = \"{relayer}\"\ninterval = \"1h\"")
    };
    // [log_heads] without [checkpoints] is refused.
    let cfg: NodeConfig =
        toml::from_str(&format!("{}{}", anvil, heads("0x00000000000000000000000000000000000000aa", OTHER_RELAYER)))
            .unwrap();
    let err = cfg.validate().unwrap_err();
    assert!(err.to_string().contains("[log_heads] requires [checkpoints]"), "{err:#}");
    // The checkpoint relayer cannot double as the log-head relayer: nonce tracking assumes one sender.
    let cfg: NodeConfig = toml::from_str(&format!(
        "{anvil}{CHECKPOINTS}{}",
        heads("0x00000000000000000000000000000000000000aa", "0x70997970C51812dc3A010C7d01b50e0d17dc79C8")
    ))
    .unwrap();
    let err = cfg.validate().unwrap_err();
    assert!(err.to_string().contains("must differ"), "{err:#}");
    // The contract must be a real address.
    let cfg: NodeConfig = toml::from_str(&format!(
        "{anvil}{CHECKPOINTS}{}",
        heads("0x0000000000000000000000000000000000000000", OTHER_RELAYER)
    ))
    .unwrap();
    let err = cfg.validate().unwrap_err();
    assert!(err.to_string().contains("contract"), "{err:#}");
    // The relayer must be a real address too.
    let cfg: NodeConfig = toml::from_str(&format!(
        "{anvil}{CHECKPOINTS}{}",
        heads("0x00000000000000000000000000000000000000aa", "0x0000000000000000000000000000000000000000")
    ))
    .unwrap();
    let err = cfg.validate().unwrap_err();
    assert!(err.to_string().contains("relayer must be non-zero"), "{err:#}");
    // A zero interval would post on every retry tick.
    let zero = heads("0x00000000000000000000000000000000000000aa", OTHER_RELAYER).replace("\"1h\"", "\"0s\"");
    let cfg: NodeConfig = toml::from_str(&format!("{anvil}{CHECKPOINTS}{zero}")).unwrap();
    let err = cfg.validate().unwrap_err();
    assert!(err.to_string().contains("interval must be non-zero"), "{err:#}");
    // A zero read interval would panic its timer, or read without pause.
    let valid = heads("0x00000000000000000000000000000000000000aa", OTHER_RELAYER);
    let liveness = "\n[liveness]\ncaller = \"0x90F79bf6EB2c4f870365E785982E1f101E93b906\"\nmin_balance = \"0.01\"";
    let (heads_zero, liveness_zero) = ("log_heads.read_interval must", "liveness.read_interval and liveness.fallback");
    for (extra, message) in [
        (format!("{valid}\nread_interval = \"0s\""), heads_zero),
        (format!("{valid}{liveness}\nread_interval = \"0s\""), liveness_zero),
        (format!("{valid}{liveness}\nfallback_interval = \"0s\""), liveness_zero),
    ] {
        let cfg: NodeConfig = toml::from_str(&format!("{anvil}{CHECKPOINTS}{extra}")).unwrap();
        assert!(cfg.validate().unwrap_err().to_string().contains(message), "{extra}");
    }
    toml::from_str::<NodeConfig>(&format!("{anvil}{CHECKPOINTS}{valid}{liveness}")).unwrap().validate().unwrap();
    // A distinct relayer beside [checkpoints] validates.
    let cfg: NodeConfig = toml::from_str(&format!(
        "{anvil}{CHECKPOINTS}{}",
        heads("0x00000000000000000000000000000000000000aa", OTHER_RELAYER)
    ))
    .unwrap();
    cfg.validate().unwrap();
    // Without an interval, heads post hourly: the owner's default.
    let hourly = heads("0x00000000000000000000000000000000000000aa", OTHER_RELAYER).replace("\ninterval = \"1h\"", "");
    let cfg: NodeConfig = toml::from_str(&format!("{anvil}{CHECKPOINTS}{hourly}")).unwrap();
    assert_eq!(cfg.log_heads.unwrap().interval, std::time::Duration::from_secs(3600));
}

#[test]
fn rotation_needs_log_heads() {
    const POSTING: &str = "\n[checkpoints]\nrpc_url = \"http://127.0.0.1:8545\"\
        \nrelayer = \"0x70997970C51812dc3A010C7d01b50e0d17dc79C8\"\nretry_interval = \"5s\"\n\
        rpc_timeout = \"5s\"";
    const HEADS: &str = "\n[log_heads]\ncontract = \"0x00000000000000000000000000000000000000aa\"\n\
        relayer = \"0x3C44CdDdB6a900fa2b585dd299e03d12FA4293BC\"\ninterval = \"1h\"";
    let rotating =
        std::fs::read_to_string(ANVIL).unwrap().replace("rotation_enabled = false", "rotation_enabled = true");
    let cfg: NodeConfig = toml::from_str(&format!("{rotating}{POSTING}")).unwrap();
    let err = cfg.validate().unwrap_err().to_string();
    assert!(err.contains("operator.rotation_enabled") && err.contains("[log_heads]"), "{err}");
    let cfg: NodeConfig = toml::from_str(&format!("{rotating}{POSTING}{HEADS}")).unwrap();
    cfg.validate().unwrap();
    // Without rotation, log heads stay optional.
    let single = std::fs::read_to_string(ANVIL).unwrap();
    let cfg: NodeConfig = toml::from_str(&format!("{single}{POSTING}")).unwrap();
    cfg.validate().unwrap();
}

#[test]
fn signed_requests_take_their_domain_from_the_custody_chain_and_vault() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    assert_eq!(toml::from_str::<NodeConfig>(&dev).unwrap().client_auth().unwrap(), ClientAuth::Unsigned);
    let vault = "0x5fbdb2315678afecb367f032d93f642f64180aa3";
    let signed = dev
        .replace("auth = \"none\"", "auth = \"eip712\"")
        .replace("chain_id = 31337", "chain_id = 42161")
        .replace("vault = \"0x0000000000000000000000000000000000000000\"", &format!("vault = \"{vault}\""));
    let cfg: NodeConfig = toml::from_str(&signed).unwrap();
    assert_eq!(cfg.client_auth().unwrap(), ClientAuth::Eip712 { chain_id: 42_161, vault: vault.parse().unwrap() });
}

#[test]
fn the_operator_is_its_public_keys_address_under_the_custody_chain_and_vault() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let operator = toml::from_str::<NodeConfig>(&dev).unwrap().operator().unwrap();
    // The address of the local test key 0x4242…42.
    let address: AccountId = "0x17c5185167401ed00cf5f5b2fc97d9bbfdb7d025".parse().unwrap();
    assert_eq!(operator, Operator { address, chain_id: 31_337, vault: AccountId([0; 20]), pq_key_id: None });
    let uncompressed = dev.split("public_key = \"0x04").nth(1).unwrap().split('"').next().unwrap();
    let compressed = format!("0x03{}", &uncompressed[..64]);
    let text = dev.replace(&format!("0x04{uncompressed}"), &compressed);
    assert_eq!(toml::from_str::<NodeConfig>(&text).unwrap().operator().unwrap(), operator);

    let private_key = "0x4242424242424242424242424242424242424242424242424242424242424242";
    let off_curve = format!("0x04{}", "00".repeat(64));
    for bad in [private_key, off_curve.as_str(), "operator"] {
        let text = dev.replace(&format!("0x04{uncompressed}"), bad);
        let err = toml::from_str::<NodeConfig>(&text).unwrap().validate().unwrap_err();
        assert!(err.to_string().contains("operator.public_key"), "{bad}: {err:#}");
    }
}

#[test]
fn a_logging_level_that_hides_the_nodes_errors_fails_the_boot() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let level = |level: &str| dev.replace("level = \"info\"", &format!("level = \"{level}\""));
    let refused = [
        "warning",
        "",
        "off",
        "engine_node=off",
        "info,engine_node=off",
        "engine_node::node=error",
        "error,engine_node::sequencer=off",
        "info,engine_node::custody=0",
        "info,engine_node:=off",
        "info,engine=off",
        "info,engine_node::feeds[{venue}]=off",
    ];
    for refused in refused {
        let err = toml::from_str::<NodeConfig>(&level(refused)).unwrap().validate().unwrap_err();
        assert!(format!("{err:#}").contains("logging.level must enable at least"), "{refused:?}: {err:#}");
    }
    // A span-scoped directive only enables events in its scope, and another crate is not the node.
    let accepted = [
        "error",
        "warn",
        "debug",
        "off,engine_node=error",
        "info,hyper=off,engine_node::feeds=error",
        "info,engine_node::trusted_time[sample]=off",
        "info,engine_node::feeds[{venue=kraken}]=off",
        "info,engine_core=off",
    ];
    for accepted in accepted {
        toml::from_str::<NodeConfig>(&level(accepted))
            .unwrap()
            .validate()
            .unwrap_or_else(|e| panic!("{accepted}: {e:#}"));
    }
}

#[test]
fn the_dev_config_checks_time_against_three_roughtime_servers() {
    let cfg = NodeConfig::load(Path::new(DEV)).unwrap();
    let keys: Vec<String> = cfg.time.servers.iter().map(|s| STANDARD.encode(s.public_key.as_bytes())).collect();
    assert_eq!(
        keys,
        [
            "AW5uAoTSTDfG5NfY1bTh08GUnOqlRb+HVhbJ3ODJvsE=",
            "v2CievhgKsxzlWPwIkYFUXeA51Akhkv5uhJCj1/kbiY=",
            "iBVjxg/1j7y1+kQUTBYdTabxCppesU/07D4PMDJk2WA=",
        ]
    );
    assert_eq!(cfg.time.max_drift, Duration::from_secs(15));
}

#[test]
fn a_public_key_that_is_not_32_bytes_of_base64_fails_the_boot() {
    let key = "AW5uAoTSTDfG5NfY1bTh08GUnOqlRb+HVhbJ3ODJvsE=";
    for bad in
        ["not base64!", "AW5uAoTSTDfG5NfY1bTh08GUnOqlRb+HVhbJ3ODJvg==", "AW5uAoTSTDfG5NfY1bTh08GUnOqlRb+HVhbJ3ODJvsEA"]
    {
        let text = std::fs::read_to_string(DEV).unwrap().replace(key, bad);
        assert!(toml::from_str::<NodeConfig>(&text).is_err(), "{bad}");
    }
}

#[test]
fn fewer_than_two_servers_or_a_key_listed_twice_is_refused() {
    let mut cfg = NodeConfig::load(Path::new(DEV)).unwrap();
    cfg.time.servers.truncate(1);
    assert!(format!("{:#}", cfg.validate().unwrap_err()).contains("at least two servers"));

    let mut cfg = NodeConfig::load(Path::new(DEV)).unwrap();
    cfg.time.servers[2].public_key = cfg.time.servers[0].public_key;
    assert!(format!("{:#}", cfg.validate().unwrap_err()).contains("same public key twice"));
}

#[test]
fn a_zero_drift_bound_or_sampling_interval_is_refused() {
    for (from, to) in [("max_drift = \"15s\"", "max_drift = \"0s\""), ("interval = \"10s\"", "interval = \"0s\"")] {
        let text = std::fs::read_to_string(DEV).unwrap().replace(from, to);
        let cfg: NodeConfig = toml::from_str(&text).unwrap();
        assert!(format!("{:#}", cfg.validate().unwrap_err()).contains("time.max_drift and time.interval"), "{to}");
    }
}

#[test]
fn a_round_that_could_outlast_the_grace_is_refused() {
    let mut cfg = NodeConfig::load(Path::new(DEV)).unwrap();
    cfg.time.max_drift = Duration::from_millis(24_999);
    assert!(cfg.validate().is_ok());
    cfg.time.max_drift = Duration::from_secs(25);
    assert!(format!("{:#}", cfg.validate().unwrap_err()).contains("twice time.max_drift"));
}

#[test]
fn a_server_address_must_be_host_and_port() {
    for (address, ok) in [
        ("rough.time.nl:2002", true),
        ("[::1]:5319", true),
        ("rough.time.nl", false),
        (":2002", false),
        ("a:99999", false),
    ] {
        let mut cfg = NodeConfig::load(Path::new(DEV)).unwrap();
        cfg.time.servers[0].address = address.into();
        assert_eq!(cfg.validate().is_ok(), ok, "{address}");
    }
}

#[test]
fn a_history_retention_of_zero_or_beyond_millisecond_range_is_refused() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    for (retention, refused) in [
        ("0s", Some("must be non-zero")),
        ("300000000years", Some("too long")),
        ("1ms", None),
        ("292000000years", None),
    ] {
        let text = dev.replace("retention = \"365d\"", &format!("retention = \"{retention}\""));
        assert_ne!(text, dev, "the replacement must change the config");
        let checked = toml::from_str::<NodeConfig>(&text).unwrap().validate();
        match refused {
            Some(cause) => assert!(format!("{:#}", checked.unwrap_err()).contains(cause), "{retention}"),
            None => checked.unwrap(),
        }
    }
}

#[test]
fn a_zero_tick_is_refused() {
    let text = std::fs::read_to_string(DEV).unwrap().replace("tick = \"250ms\"", "tick = \"0s\"");
    let cfg: NodeConfig = toml::from_str(&text).unwrap();
    assert!(cfg.validate().is_err());
}

#[test]
fn the_committed_anvil_config_loads_with_evm_custody_and_no_genesis_capital() {
    let cfg = NodeConfig::load(Path::new(ANVIL)).unwrap();
    assert_eq!(cfg.custody.provider, CustodyProvider::Evm);
    assert_eq!(cfg.custody.evm.unwrap().finality_tag, FinalityTag::Safe);
    assert_eq!(cfg.genesis.house_capital, engine_core::Fixed::ZERO);
}

#[test]
fn the_custody_section_must_match_its_provider() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let evm_without_section = dev
        .replace("provider = \"mock\"\nchain_id", "provider = \"evm\"\nchain_id")
        .replace("auth = \"none\"", "auth = \"eip712\"");
    assert_validation_fails(&evm_without_section, "needs a [custody.evm] section");
    let anvil = std::fs::read_to_string(ANVIL).unwrap();
    let mock_with_section = anvil.replace("provider = \"evm\"", "provider = \"mock\"");
    assert_validation_fails(&mock_with_section, "[custody.evm] is set");
    assert_validation_fails(&anvil.replace("max_block_range = 1000", "max_block_range = 0"), "must be non-zero");
    assert_validation_fails(
        &anvil.replace("finality_stalled_after = \"5m\"", "finality_stalled_after = \"0s\""),
        "custody.evm.finality_stalled_after must be non-zero",
    );
    assert_validation_fails(&anvil.replace("http://127.0.0.1:8545", "not a url"), "custody.evm.providers.rpc_url");
}

#[test]
fn the_distribution_history_is_bounded() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let with = |limit: &str| format!("{dev}\n[stats]\ndistribution_limit = {limit}\n");
    toml::from_str::<NodeConfig>(&with("100000")).unwrap().validate().expect("the most is allowed");
    for bad in ["0", "100001"] {
        assert_validation_fails(&with(bad), "stats.distribution_limit must be 1 to 100000");
    }
}

#[test]
fn genesis_house_capital_is_refused_with_evm_custody() {
    let anvil = std::fs::read_to_string(ANVIL).unwrap();
    let text = anvil.replace("house_capital = \"0\"", "house_capital = \"1000\"");
    assert_ne!(text, anvil, "the replacement must change the config");
    assert_validation_fails(&text, "genesis.house_capital must be zero with EVM custody");
}

#[test]
fn the_rpc_url_is_redacted_from_debug_output() {
    let text = std::fs::read_to_string(ANVIL).unwrap().replace("127.0.0.1:8545", "rpc.example/v2/secret-key");
    let cfg: NodeConfig = toml::from_str(&text).unwrap();
    let printed = format!("{cfg:?}");
    assert!(printed.contains("SecretUrl(<redacted>)"), "{printed}");
    assert!(!printed.contains("secret-key"), "{printed}");
}

#[test]
fn a_plain_http_rpc_url_is_refused_unless_it_is_a_literal_loopback_address() {
    let anvil = std::fs::read_to_string(ANVIL).unwrap();
    let remote = anvil.replace("http://127.0.0.1:8545", "http://rpc.example/v2/key");
    assert_validation_fails(&remote, "must use https");
    // `localhost` resolves through the host's `/etc/hosts`, so only literal loopback passes.
    assert_validation_fails(&anvil.replace("127.0.0.1:8545", "localhost:8545"), "must use https");
    let cfg: NodeConfig = toml::from_str(&remote.replace("http://rpc.example", "https://rpc.example")).unwrap();
    cfg.validate().unwrap();
}

#[test]
fn a_malformed_config_line_is_named_but_never_quoted() {
    let anvil = std::fs::read_to_string(ANVIL).unwrap();
    let line = anvil.lines().position(|l| l.contains("rpc_url")).unwrap() + 1;
    let text =
        anvil.replace("rpc_url = \"http://127.0.0.1:8545\"", "rpc_url = [\"https://rpc.example/v2/secret-key\"]");
    let dir = crate::test_support::scratch_dir("config-malformed-line");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    std::fs::write(&path, text).unwrap();

    let err = format!("{:#}", NodeConfig::load(&path).unwrap_err());
    assert!(err.contains(&format!("line {line}:")), "{err}");
    assert!(!err.contains("secret-key"), "{err}");
}

// ── Helpers ──

#[test]
fn the_committed_venue_feeds_price_both_crypto_markets_from_coinbase_and_kraken() {
    let mut cfg = NodeConfig::load(Path::new(DEV)).unwrap();
    cfg.feeds.provider = FeedProvider::Venues;
    cfg.validate().unwrap();
    let connections = cfg.feeds.venues.unwrap().connections;
    let venues: Vec<Venue> = connections.iter().map(|c| c.venue).collect();
    assert_eq!(venues, [Venue::Coinbase, Venue::Kraken]);
    for conn in connections {
        let markets: Vec<MarketId> = conn.symbols.iter().map(|s| s.market).collect();
        // The knock-out markets, 41 and 42, take BTC-USD's quotes in the engine and are named by no feed.
        assert_eq!(markets, [1, 2], "{}", conn.venue.name());
    }
}

#[test]
fn venue_settings_that_would_fail_silently_are_refused() {
    type Edit = fn(&mut VenuesSection);
    let cases: [(&str, Edit); 12] = [
        ("non-zero", |v| v.timeout = Duration::ZERO),
        ("non-zero", |v| v.reconnect_min = Duration::ZERO),
        ("non-zero", |v| v.stale_after = Duration::ZERO),
        ("exceeds reconnect_max", |v| v.reconnect_max = v.reconnect_min / 2),
        ("no connections", |v| v.connections.clear()),
        ("must be wss://", |v| v.connections[0].url = "ws://advanced-trade-ws.coinbase.com".into()),
        ("must be on coinbase.com", |v| v.connections[0].url = "wss://ws.kraken.com/v2".into()),
        ("must be on coinbase.com", |v| v.connections[0].url = "wss://coinbase.com.example.net".into()),
        ("must be on coinbase.com", |v| v.connections[0].url = "wss://evilcoinbase.com".into()),
        ("has no symbols", |v| v.connections[0].symbols.clear()),
        ("lists market 1 twice", |v| v.connections[0].symbols[1].market = 1),
        ("lists symbol BTC-USD twice", |v| v.connections[0].symbols[1].symbol = "BTC-USD".into()),
    ];
    for (expected, edit) in cases {
        let mut cfg = NodeConfig::load(Path::new(DEV)).unwrap();
        edit(cfg.feeds.venues.as_mut().unwrap());
        let err = format!("{:#}", cfg.validate().unwrap_err());
        assert!(err.contains(expected), "expected {expected:?}, got {err}");
    }
}

/// A venue read on two connections, each with its own URL, is redundancy: both may quote the same
/// instruments, as one source. The same URL twice is refused, since a venue's alerts name a
/// connection by it.
#[test]
fn a_venue_may_be_read_on_two_connections_with_their_own_urls() {
    let mut cfg = NodeConfig::load(Path::new(DEV)).unwrap();
    let venues = cfg.feeds.venues.as_mut().unwrap();
    let kraken = venues.connections.iter().find(|conn| conn.venue == Venue::Kraken).unwrap().clone();
    venues.connections.push(VenueConnection { url: format!("{}?connection=2", kraken.url), ..kraken.clone() });
    cfg.validate().unwrap();

    cfg.feeds.venues.as_mut().unwrap().connections.last_mut().unwrap().url = kraken.url.clone();
    let err = format!("{:#}", cfg.validate().unwrap_err());
    assert!(err.contains("kraken lists url wss://ws.kraken.com/v2 twice"), "{err}");
}

#[test]
fn a_zero_api_timeout_is_refused() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    for (from, to) in [
        ("send_timeout = \"30s\"", "send_timeout = \"0s\""),
        ("read_timeout = \"30s\"", "read_timeout = \"0s\""),
        ("handshake_timeout = \"10s\"", "handshake_timeout = \"0s\""),
    ] {
        let cfg: NodeConfig = toml::from_str(&dev.replace(from, to)).unwrap();
        assert!(cfg.validate().is_err(), "{to}");
    }
}

#[test]
fn a_zero_api_rate_or_cap_fails_the_boot() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    for (from, to) in [
        ("per_ip = { per_second = 50,", "per_ip = { per_second = 0,"),
        ("per_second = 10, burst = 20 }", "per_second = 10, burst = 0 }"),
        ("max_subscribers = 256", "max_subscribers = 0"),
    ] {
        // Each edit touches one value, so nothing else can be what fails the parse.
        assert_eq!(dev.matches(from).count(), 1, "{from}");
        assert!(toml::from_str::<NodeConfig>(&dev.replace(from, to)).is_err(), "{to}");
    }
}

fn assert_validation_fails(text: &str, expected: &str) {
    let cfg: NodeConfig = toml::from_str(text).unwrap();
    let err = format!("{:#}", cfg.validate().unwrap_err());
    assert!(err.contains(expected), "{err}");
}

#[test]
fn genesis_stress_and_toxicity_spreads_that_reach_the_price_fail_the_boot() {
    let mut cfg: NodeConfig = toml::from_str(&std::fs::read_to_string(DEV).unwrap()).unwrap();
    cfg.validate().unwrap();
    let top = cfg.genesis.params.stress_levels.len() - 1;
    cfg.genesis.params.stress_levels[top].min_spread_bps = 10_000;
    let err = cfg.validate().unwrap_err();
    assert!(format!("{err:#}").contains("reach the price"), "{err:#}");
}
