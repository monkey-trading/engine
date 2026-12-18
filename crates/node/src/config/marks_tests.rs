//! The `[history.marks]` section: defaults when absent, retention bounds, and the backfill
//! endpoint's transport pinning.

use super::*;

use crate::test_support::DEV_CONFIG as DEV;

/// The dev config with `section` spliced into its `[history]` table, after `retention`, keeping
/// the parent table's required keys.
fn with_marks(section: &str) -> String {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let anchor = "retention = \"365d\"\n";
    let at = dev.find(anchor).expect("the dev config's history retention") + anchor.len();
    format!("{}{section}\n{}", &dev[..at], &dev[at..])
}

#[test]
fn absent_marks_runs_the_cache_with_defaults_and_no_backfill() {
    let cfg = NodeConfig::load(Path::new(DEV)).unwrap();
    assert!(cfg.history.marks.is_none());
    assert!(cfg.validate().is_ok());
}

#[test]
fn defaults_apply_field_by_field() {
    let text = with_marks("[history.marks]\n");
    let cfg: NodeConfig = toml::from_str(&text).unwrap();
    cfg.validate().unwrap();
    let marks = cfg.history.marks.unwrap();
    assert_eq!(marks.retention_1s, default_marks_retention_1s());
    assert_eq!(marks.retention_1m, default_marks_retention_1m());
    assert_eq!(marks.retention_1h, default_marks_retention_1h());
    assert_eq!(marks.retention_1d, None);
    assert!(marks.backfill.is_none());
}

#[test]
fn a_zero_retention_or_a_zero_depth_is_refused() {
    let text = with_marks("[history.marks]\nretention_1m = \"0s\"\n");
    let cfg: NodeConfig = toml::from_str(&text).unwrap();
    assert!(cfg.validate().is_err());
    let text = with_marks(
        "[history.marks.backfill]\nenabled = true\nbase_url = \"https://api.exchange.coinbase.com\"\ndepth_1m = \"0s\"\ndepth_1h = \"1d\"\ndepth_1d = \"1d\"\n",
    );
    let cfg: NodeConfig = toml::from_str(&text).unwrap();
    assert!(cfg.validate().is_err());
}

#[test]
fn the_backfill_endpoint_is_the_venues_own_over_tls() {
    let section = |base_url: &str| {
        with_marks(&format!(
            "[history.marks.backfill]\nenabled = true\nbase_url = \"{base_url}\"\ndepth_1m = \"60d\"\ndepth_1h = \"2y\"\ndepth_1d = \"2y\"\n"
        ))
    };
    for url in
        ["https://api.exchange.coinbase.com", "https://coinbase.com", "http://127.0.0.1:8080", "http://localhost:9999"]
    {
        let cfg: NodeConfig = toml::from_str(&section(url)).unwrap();
        cfg.validate().unwrap_or_else(|e| panic!("{url}: {e:#}"));
    }
    for url in [
        "http://api.exchange.coinbase.com",
        "https://candles.example.com",
        "https://notcoinbase.com",
        "ftp://api.exchange.coinbase.com",
        "not a url",
    ] {
        let cfg: NodeConfig = toml::from_str(&section(url)).unwrap();
        assert!(cfg.validate().is_err(), "{url} validated");
    }
}

#[test]
fn a_production_build_refuses_a_plaintext_backfill_endpoint() {
    let cfg: NodeConfig = toml::from_str(&with_marks(
        "[history.marks.backfill]\nenabled = true\nbase_url = \"http://127.0.0.1:8080\"\ndepth_1m = \"60d\"\ndepth_1h = \"2y\"\ndepth_1d = \"2y\"\n",
    ))
    .unwrap();
    assert!(cfg.history.marks.as_ref().unwrap().backfill.as_ref().unwrap().validate(true).is_err());
    assert!(cfg.history.marks.as_ref().unwrap().validate(true).is_err());
}

/// A backfill section with a Massive and an Alpaca sub-section, each at `base_url`.
fn with_vendors(massive_url: &str, alpaca_url: &str) -> String {
    with_marks(&format!(
        "[history.marks.backfill]\nenabled = true\nbase_url = \"https://api.exchange.coinbase.com\"\ndepth_1m = \"7d\"\ndepth_1h = \"60d\"\ndepth_1d = \"2y\"\n\
         [history.marks.backfill.massive]\nbase_url = \"{massive_url}\"\nrequests_per_minute = 300\ndepth_1m = \"7d\"\ndepth_1h = \"60d\"\ndepth_1d = \"2y\"\n\
         [history.marks.backfill.alpaca]\nbase_url = \"{alpaca_url}\"\nrequests_per_minute = 150\ndepth_1m = \"7d\"\ndepth_1h = \"60d\"\ndepth_1d = \"2y\"\n"
    ))
}

#[test]
fn each_vendor_endpoint_is_the_vendors_own_over_tls() {
    let good = ["https://api.massive.com", "http://127.0.0.1:9000"];
    for massive in good {
        let cfg: NodeConfig = toml::from_str(&with_vendors(massive, "https://data.alpaca.markets")).unwrap();
        cfg.validate().unwrap_or_else(|e| panic!("{massive}: {e:#}"));
    }
    for (massive, alpaca) in [
        ("https://api.massive.com.evil.example", "https://data.alpaca.markets"),
        ("https://api.massive.com", "https://data.alpaca.markets.example.com"),
        ("https://api.massive.com", "https://api.massive.com"),
        ("http://api.massive.com", "https://data.alpaca.markets"),
        ("https://data.alpaca.markets", "https://data.alpaca.markets"),
    ] {
        let cfg: NodeConfig = toml::from_str(&with_vendors(massive, alpaca)).unwrap();
        assert!(cfg.validate().is_err(), "{massive} and {alpaca} validated");
    }
}

#[test]
fn a_vendor_section_needs_a_plan_rate_and_positive_depths() {
    let text = with_vendors("https://api.massive.com", "https://data.alpaca.markets");
    for (from, to) in [
        ("requests_per_minute = 300", "requests_per_minute = 0"),
        (
            "depth_1m = \"7d\"\ndepth_1h = \"60d\"\ndepth_1d = \"2y\"\n[history.marks.backfill.alpaca]",
            "depth_1m = \"0s\"\ndepth_1h = \"60d\"\ndepth_1d = \"2y\"\n[history.marks.backfill.alpaca]",
        ),
    ] {
        let cfg: NodeConfig = toml::from_str(&text.replacen(from, to, 1)).unwrap();
        assert!(cfg.validate().is_err(), "{to}");
    }
    assert!(toml::from_str::<NodeConfig>(&text.replace("requests_per_minute = 300\n", "")).is_err(), "no rate");
}

/// A production build refuses an enabled vendor backfill whose connection names no delivered key.
#[test]
fn a_production_build_refuses_a_vendor_backfill_without_its_key() {
    let mut cfg: NodeConfig =
        toml::from_str(&with_vendors("https://api.massive.com", "https://data.alpaca.markets")).unwrap();
    cfg.refuse_unkeyed_backfills(false).unwrap();
    let err = cfg.refuse_unkeyed_backfills(true).unwrap_err().to_string();
    assert!(err.contains("history.marks.backfill.massive") && err.contains("key"), "{err}");

    let secret = |name: &str| SecretName::try_from(name.to_owned()).unwrap();
    let symbol = || vec![VenueSymbol { market: 40, symbol: "AAPL".into(), contract: None }];
    let mut massive = VenueConnection::public(Venue::Massive, "wss://socket.massive.com/stocks".into(), symbol());
    massive.api_key_secret = Some(secret("massive_api_key"));
    let ms = std::time::Duration::from_millis;
    cfg.feeds.venues = Some(VenuesSection {
        quoted_from: None,
        timeout: ms(10_000),
        reconnect_min: ms(500),
        reconnect_max: ms(30_000),
        stale_after: ms(1_000),
        min_quote_spacing: ms(10),
        ping_interval: ms(1_000),
        max_delay: ms(2_000),
        connections: vec![massive],
    });
    let err = cfg.refuse_unkeyed_backfills(true).unwrap_err().to_string();
    assert!(err.contains("alpaca"), "Massive is keyed, Alpaca is not: {err}");

    let mut alpaca = VenueConnection::public(Venue::Alpaca, "wss://stream.data.alpaca.markets/v2/sip".into(), symbol());
    alpaca.key_pair = Some(KeyPairSection {
        key_id_env: None,
        secret_key_env: None,
        key_id_secret: Some(secret("alpaca_key_id")),
        secret_key_secret: Some(secret("alpaca_secret_key")),
    });
    cfg.feeds.venues.as_mut().unwrap().connections.push(alpaca);
    cfg.refuse_unkeyed_backfills(true).unwrap();
    cfg.history.marks.as_mut().unwrap().backfill.as_mut().unwrap().enabled = false;
    cfg.feeds.venues.as_mut().unwrap().connections.clear();
    cfg.refuse_unkeyed_backfills(true).unwrap();
}

/// The backfill authenticates a vendor's markets with one key, so connections that name different keys are
/// refused at load rather than backfilled under the first.
#[test]
fn a_vendor_backfill_with_connections_naming_different_keys_is_refused() {
    let mut cfg: NodeConfig =
        toml::from_str(&with_vendors("https://api.massive.com", "https://data.alpaca.markets")).unwrap();
    let secret = |name: &str| Some(SecretName::try_from(name.to_owned()).unwrap());
    let ms = std::time::Duration::from_millis;
    let connection = |name: &str, path: &str| {
        let mut conn = VenueConnection::public(
            Venue::Massive,
            format!("wss://socket.massive.com/{path}"),
            vec![VenueSymbol { market: 10, symbol: "EUR-USD".into(), contract: None }],
        );
        conn.api_key_secret = secret(name);
        conn
    };
    cfg.feeds.venues = Some(VenuesSection {
        quoted_from: None,
        timeout: ms(10_000),
        reconnect_min: ms(500),
        reconnect_max: ms(30_000),
        stale_after: ms(1_000),
        min_quote_spacing: ms(10),
        ping_interval: ms(1_000),
        max_delay: ms(2_000),
        connections: vec![connection("massive_a", "forex"), connection("massive_a", "futures")],
    });
    cfg.check_one_backfill_key().unwrap();
    cfg.feeds.venues.as_mut().unwrap().connections.push(connection("massive_b", "stocks"));
    let err = cfg.check_one_backfill_key().unwrap_err().to_string();
    assert!(err.contains("massive backfill reads one key"), "{err}");
    cfg.history.marks.as_mut().unwrap().backfill.as_mut().unwrap().massive = None;
    cfg.check_one_backfill_key().unwrap();
}
