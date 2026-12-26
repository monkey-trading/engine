//! The config file's hash, which the attestation binds, a production build's refusal of mock
//! providers, of fresh-account budgets, request bursts and quote markets above its values, of an
//! `http` origin and of a venue whose pong order is not measured, and its load of each config a
//! release ships.

use super::*;

use crate::test_support::DEV_CONFIG as DEV;

#[test]
fn the_config_hash_is_the_sha256_of_the_file_bytes() {
    let cfg = NodeConfig::load(Path::new(DEV)).unwrap();
    // The value `sha256sum config/dev.toml` prints, so anyone can check a published config.
    let expected: [u8; 32] = Sha256::digest(std::fs::read(DEV).unwrap()).into();
    assert_eq!(cfg.file_sha256, expected);
    // Only `load` reads a file; the hash is not a config key, even holding 32 bytes.
    let key = format!("file_sha256 = [{}]\n[node]", ["0"; 32].join(", "));
    let text = std::fs::read_to_string(DEV).unwrap().replacen("[node]", &key, 1);
    let err = toml::from_str::<NodeConfig>(&text).unwrap_err().to_string();
    assert!(err.contains("unknown field `file_sha256`"), "{err}");
}

#[test]
fn a_production_build_refuses_each_mock_provider() {
    let mut cfg: NodeConfig = toml::from_str(&std::fs::read_to_string(DEV).unwrap()).unwrap();
    let err = cfg.refuse_mocks(true).unwrap_err().to_string();
    for key in ["tee.provider", "custody.provider", "feeds.provider"] {
        assert!(err.contains(key), "{key} missing from: {err}");
    }

    // With every provider real, nothing is refused; with one mock, only that one is named.
    cfg.tee.provider = TeeProvider::ConfigfsTsm;
    cfg.custody.provider = CustodyProvider::Evm;
    cfg.feeds.provider = FeedProvider::Venues;
    cfg.refuse_mocks(true).unwrap();
    for (key, set_mock) in [
        ("tee.provider", (|c: &mut NodeConfig| c.tee.provider = TeeProvider::Mock) as fn(&mut NodeConfig)),
        ("custody.provider", |c| c.custody.provider = CustodyProvider::Mock),
        ("feeds.provider", |c| c.feeds.provider = FeedProvider::Mock),
    ] {
        let mut one: NodeConfig = toml::from_str(&std::fs::read_to_string(DEV).unwrap()).unwrap();
        one.tee.provider = TeeProvider::ConfigfsTsm;
        one.custody.provider = CustodyProvider::Evm;
        one.feeds.provider = FeedProvider::Venues;
        set_mock(&mut one);
        let err = one.refuse_mocks(true).unwrap_err().to_string();
        assert!(err.contains(&format!("{key} set to")), "{err}");
        assert_eq!(err.matches(".provider").count(), 1, "{err}");
    }
}

#[test]
fn a_production_build_refuses_fresh_account_budgets_above_its_values() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let load = |text: &str| toml::from_str::<NodeConfig>(text).unwrap();
    // The dev config's rates are refused, naming the budget; a dev build accepts them.
    let cfg = load(&dev);
    cfg.api.refuse_dev_fresh_budgets(false).unwrap();
    let err = cfg.api.refuse_dev_fresh_budgets(true).unwrap_err().to_string();
    assert!(err.contains("api.fresh_accounts.shared at most 60 a minute with a burst of 120"), "{err}");

    // The production values pass, and any one of rate or burst above them is refused.
    let at_ceiling = dev
        .replace("shared = { per_minute = 3000, burst = 100 }", "shared = { per_minute = 60, burst = 120 }")
        .replace("per_client = { per_minute = 600, burst = 20 }", "per_client = { per_minute = 12, burst = 6 }");
    let cfg = load(&at_ceiling);
    cfg.validate().unwrap();
    cfg.api.refuse_dev_fresh_budgets(true).unwrap();
    for (from, to, key) in [
        ("shared = { per_minute = 60,", "shared = { per_minute = 61,", "shared"),
        ("burst = 120 }", "burst = 121 }", "shared"),
        ("per_client = { per_minute = 12,", "per_client = { per_minute = 13,", "per_client"),
        ("burst = 6 }", "burst = 7 }", "per_client"),
    ] {
        let err = load(&at_ceiling.replace(from, to)).api.refuse_dev_fresh_budgets(true).unwrap_err().to_string();
        assert!(err.contains(&format!("api.fresh_accounts.{key} at most")), "{to}: {err}");
    }
}

#[test]
fn a_production_build_refuses_request_bursts_above_its_value() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let load = |text: &str| toml::from_str::<NodeConfig>(text).unwrap();
    // The dev config's two seconds pass in either build.
    let cfg = load(&dev);
    cfg.api.refuse_dev_request_bursts(false).unwrap();
    cfg.api.refuse_dev_request_bursts(true).unwrap();
    for (key, from) in [("account", "\naccount = 2"), ("session_key", "\nsession_key = 2")] {
        let seconds = |seconds: u32| load(&dev.replace(from, &format!("\n{key} = {seconds}")));
        seconds(5).api.refuse_dev_request_bursts(true).unwrap();
        seconds(6).api.refuse_dev_request_bursts(false).unwrap();
        let err = seconds(6).api.refuse_dev_request_bursts(true).unwrap_err().to_string();
        assert!(err.contains(&format!("api.request_bursts.{key} at most 5 seconds")), "{key}: {err}");
    }
    // Both buckets are named, with at least a second, and nothing else is.
    for text in [
        dev.replace("[api.request_bursts]", "[api.bursts]"),
        dev.replace("\naccount = 2", "\naccount = 0"),
        dev.replace("\nsession_key = 2", ""),
        dev.replace("\nsession_key = 2", "\nsession_key = 2\nburst = 2"),
    ] {
        assert!(toml::from_str::<NodeConfig>(&text).is_err());
    }
}

#[test]
fn a_production_build_refuses_more_quote_markets_than_its_value() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    assert!(dev.contains("\nquote_max_markets = 4\n"));
    let markets = |markets: usize| {
        let text = dev.replace("\nquote_max_markets = 4\n", &format!("\nquote_max_markets = {markets}\n"));
        toml::from_str::<NodeConfig>(&text).unwrap()
    };
    markets(4).api.refuse_dev_quote_markets(true).unwrap();
    markets(5).api.refuse_dev_quote_markets(false).unwrap();
    let err = markets(5).api.refuse_dev_quote_markets(true).unwrap_err().to_string();
    assert!(err.contains("api.quote_max_markets at most 4, and the config sets 5"), "{err}");
}

#[test]
fn a_dev_build_accepts_mock_providers() {
    let cfg: NodeConfig = toml::from_str(&std::fs::read_to_string(DEV).unwrap()).unwrap();
    cfg.refuse_mocks(false).unwrap();
}

// The production lane runs the tests named `production_build`; a production build refuses the
// dev config every other test loads.
#[cfg(feature = "production")]
#[test]
fn a_production_build_refuses_the_dev_config_at_load() {
    // Without the dev origin, which is refused first as `http`.
    let text: String = std::fs::read_to_string(DEV)
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with("allowed_origins"))
        .map(|l| format!("{l}\n"))
        .collect();
    let dir = crate::test_support::scratch_dir("production-dev-config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("node.toml");
    std::fs::write(&path, text).unwrap();
    let err = NodeConfig::load(&path).unwrap_err();
    assert!(format!("{err:#}").contains("a production build refuses mock providers"), "{err:#}");
}

// A production build refuses an `http` origin at load, before any other check can pass the file.
#[cfg(feature = "production")]
#[test]
fn a_production_build_refuses_an_http_origin_at_load() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    assert!(dev.contains("allowed_origins = [\"http://localhost:3000\"]"));
    let dir = crate::test_support::scratch_dir("production-origin");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("node.toml");
    std::fs::write(&path, dev).unwrap();
    let err = NodeConfig::load(&path).unwrap_err();
    assert!(format!("{err:#}").contains("allows only https origins"), "{err:#}");
}

// The production lane runs the tests named `production_build`, where `load` applies every refusal of a
// production build to each configuration a release ships, assembled as `scripts/release-files.py` does.
#[cfg(feature = "production")]
#[test]
fn a_production_build_loads_each_release_config() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let dir = crate::test_support::scratch_dir("production-release-configs");
    std::fs::create_dir_all(&dir).unwrap();
    let mut loaded = Vec::new();
    for entry in std::fs::read_dir(format!("{root}/config/release")).unwrap() {
        let sections = entry.unwrap().path();
        if sections.extension().is_none_or(|extension| extension != "toml") {
            continue;
        }
        let name = sections.file_name().unwrap().to_string_lossy().into_owned();
        let appended = ["config/benchmark-publishers.toml", "config/production-genesis.toml"];
        let mut text = std::fs::read_to_string(&sections).unwrap();
        for part in appended {
            text.push_str(&std::fs::read_to_string(format!("{root}/{part}")).unwrap());
        }
        let path = dir.join(&name);
        std::fs::write(&path, text).unwrap();
        NodeConfig::load(&path).unwrap_or_else(|err| panic!("{name}: {err:#}"));
        loaded.push(name);
    }
    for environment in ["production.toml", "staging.toml"] {
        assert!(loaded.iter().any(|name| name == environment), "{environment} in {loaded:?}");
    }
}

// Runs in the production lane too, which filters on `production_build`.
#[test]
fn a_production_build_refuses_a_venue_whose_pong_order_is_unmeasured() {
    use Venue::*;
    let measured = [Alpaca, Bitstamp, Coinbase, CoinbaseExchange, Kraken, Massive];
    assert!(measured.into_iter().all(Venue::pong_order_measured));
    assert!(![Cme, Tradermade].into_iter().any(Venue::pong_order_measured));
    let mut cfg = super::feeds_tests::with_vendors();
    cfg.feeds.refuse_unmeasured_pong_order(false).unwrap();
    let err = cfg.feeds.refuse_unmeasured_pong_order(true).unwrap_err().to_string();
    assert!(err.contains("refuses a tradermade connection") && err.contains("#543"), "{err}");
    let venues = cfg.feeds.venues.as_mut().unwrap();
    let tradermade = venues.connections.iter().position(|conn| conn.venue == Tradermade).unwrap();
    venues.connections[tradermade].venue = Cme;
    let err = cfg.feeds.refuse_unmeasured_pong_order(true).unwrap_err().to_string();
    assert!(err.contains("refuses a cme connection"), "{err}");
    // The other vendors' pong order is measured, so their connections stand.
    let venues = cfg.feeds.venues.as_mut().unwrap();
    venues.connections.retain(|conn| conn.venue.pong_order_measured());
    assert!(!venues.connections.is_empty());
    cfg.feeds.refuse_unmeasured_pong_order(true).unwrap();
}

// The production lane's own build: `load` passes `PRODUCTION_BUILD`, so this is the check it makes.
#[cfg(feature = "production")]
#[test]
fn a_production_build_checks_each_connection_for_an_unmeasured_pong_order() {
    let cfg = super::feeds_tests::with_vendors();
    let err = cfg.feeds.refuse_unmeasured_pong_order(PRODUCTION_BUILD).unwrap_err().to_string();
    assert!(err.contains("refuses a tradermade connection"), "{err}");
}

// `load` makes the check: the production release config with a TraderMade connection added, which every refusal
// before it passes, is refused naming it.
#[cfg(feature = "production")]
#[test]
fn a_production_build_refuses_a_tradermade_connection_at_load() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let mut text = std::fs::read_to_string(format!("{root}/config/release/production.toml")).unwrap();
    for part in ["config/benchmark-publishers.toml", "config/production-genesis.toml"] {
        text.push_str(&std::fs::read_to_string(format!("{root}/{part}")).unwrap());
    }
    text.push_str(
        "\n[[feeds.venues.connections]]\nvenue = \"tradermade\"\nurl = \"wss://stream.tradermade.com/feedAdv\"\n\
         api_key_secret = \"massive_api_key\"\nsymbols = [{ market = 10, symbol = \"EURUSD\" }]\n",
    );
    let dir = crate::test_support::scratch_dir("production-tradermade");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("node.toml");
    std::fs::write(&path, text).unwrap();
    let err = NodeConfig::load(&path).unwrap_err();
    assert!(format!("{err:#}").contains("refuses a tradermade connection"), "{err:#}");
}
