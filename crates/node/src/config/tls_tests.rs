//! The `[api.tls.acme]` section: what it takes, what it refuses, and a production build's refusal of
//! the self-signed certificate alone.

use super::*;

use crate::test_support::DEV_CONFIG as DEV;

const ACME: &str = r#"
[api.tls.acme]
domain = "api.example.com"
directory_url = "https://acme-staging-v02.api.letsencrypt.org/directory"
contact = "mailto:ops@example.com"
"#;

#[test]
fn the_acme_section_takes_its_keys_and_leaves_renew_before_unset_by_default() {
    let cfg = with(ACME);
    cfg.validate().unwrap();
    let acme = &cfg.api.tls.as_ref().expect("[api.tls] from its sub-table").acme;
    assert_eq!(acme.domain, "api.example.com");
    assert_eq!(acme.contact, "mailto:ops@example.com");
    assert_eq!(acme.renew_before, None, "a third of each certificate's life");
    assert!(acme.test_ca.is_none());
    let cfg = with(&format!("{ACME}renew_before = \"30d\"\n"));
    cfg.validate().unwrap();
    assert_eq!(cfg.api.tls.unwrap().acme.renew_before, Some(Duration::from_secs(30 * 86_400)));
    with(&format!("{ACME}renew_before = \"14d\"\n")).validate().unwrap();
    assert!(toml::from_str::<NodeConfig>(&dev_with(&format!("{ACME}renewal = \"30d\"\n"))).is_err(), "unknown key");
    assert!(with("").api.tls.is_none(), "the dev config serves its self-signed certificate");
}

#[test]
fn acme_settings_a_ca_would_refuse_or_that_would_fail_every_renewal_are_refused() {
    let root = test_root();
    let cases = [
        ("lowercase DNS name", ACME.replace("api.example.com", "API.example.com")),
        ("lowercase DNS name", ACME.replace("api.example.com", "*.example.com")),
        ("lowercase DNS name", ACME.replace("api.example.com", "localhost")),
        ("lowercase DNS name", ACME.replace("api.example.com", "192.0.2.1")),
        ("lowercase DNS name", ACME.replace("api.example.com", "api..example.com")),
        ("lowercase DNS name", ACME.replace("api.example.com", "api.example.com.")),
        ("directory_url must be https", ACME.replace("https://acme-staging", "http://acme-staging")),
        ("api.tls.acme.directory_url", ACME.replace("https://acme-staging-v02.api.letsencrypt.org", "not a url")),
        ("contact must be a mailto: URL", ACME.replace("mailto:ops@example.com", "ops@example.com")),
        ("contact must be a mailto: URL", ACME.replace("mailto:ops@example.com", "mailto:")),
        ("renew_before must be at least 14 days", format!("{ACME}renew_before = \"0s\"\n")),
        ("renew_before must be at least 14 days", format!("{ACME}renew_before = \"13d\"\n")),
        ("test_ca.root must be one PEM certificate", format!("{ACME}[api.tls.acme.test_ca]\nroot = \"not a PEM\"\n")),
        (
            "test_ca.root must be one PEM certificate",
            format!("{ACME}[api.tls.acme.test_ca]\nroot = '''\n{root}{root}'''\n"),
        ),
    ];
    for (expected, section) in cases {
        let err = format!("{:#}", with(&section).validate().unwrap_err());
        assert!(err.contains(expected), "expected {expected:?}, got {err}");
    }
    // A test CA's root replaces the public roots under the mock TEE only.
    let mut cfg = with(&format!("{ACME}[api.tls.acme.test_ca]\nroot = '''\n{root}'''\n"));
    cfg.validate().unwrap();
    cfg.tee.provider = TeeProvider::ConfigfsTsm;
    let err = format!("{:#}", cfg.api.tls.as_ref().unwrap().acme.validate(cfg.tee.provider).unwrap_err());
    assert!(err.contains("test_ca requires tee.provider = \"mock\""), "{err}");
}

// Runs in the production lane too, which filters on `production_build`.
#[test]
fn a_production_build_refuses_the_self_signed_certificate_alone() {
    let err = with("").api.refuse_self_signed(true).unwrap_err().to_string();
    assert!(err.contains("a production build refuses the self-signed API certificate"), "{err}");
    with(ACME).api.refuse_self_signed(true).unwrap();
    with("").api.refuse_self_signed(false).unwrap();
}

// The production lane loads a config with every provider real: refused without the section, taken
// with it, so no check before this one stops a production config.
#[cfg(feature = "production")]
#[test]
fn a_production_build_loads_a_real_provider_config_only_with_a_public_certificate() {
    let dir = crate::test_support::scratch_dir("production-acme");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("node.toml");
    std::fs::write(&path, real_providers()).unwrap();
    let err = format!("{:#}", NodeConfig::load(&path).unwrap_err());
    assert!(err.contains("a production build refuses the self-signed API certificate"), "{err}");
    std::fs::write(&path, format!("{}{ACME}", real_providers())).unwrap();
    NodeConfig::load(&path).unwrap();
}

// A production build refuses an unsafe proxy range at load, not only when the check is called.
#[cfg(feature = "production")]
#[test]
fn a_production_build_refuses_an_unsafe_proxy_range_at_load() {
    let dir = crate::test_support::scratch_dir("production-proxy");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("node.toml");
    let with_range = |range: &str| {
        std::fs::write(&path, format!("{}{ACME}[api.proxy_protocol]\ntrusted = [\"{range}\"]\n", real_providers()))
            .unwrap();
        NodeConfig::load(&path)
    };
    for unsafe_range in ["127.0.0.2/32", "0.0.0.0/1"] {
        let err = format!("{:#}", with_range(unsafe_range).unwrap_err());
        assert!(err.contains("a production build trusts no"), "{unsafe_range}: {err}");
    }
    with_range("198.51.100.0/24").unwrap();
}

// A production build refuses at load, not only when the check is called, a genesis market fewer
// venues quote than its min_sources.
#[cfg(feature = "production")]
#[test]
fn a_production_build_refuses_a_market_its_venues_cannot_price_at_load() {
    let dir = crate::test_support::scratch_dir("production-min-sources");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("node.toml");
    let mut cfg: toml::Table = toml::from_str(&format!("{}{ACME}", real_providers())).unwrap();
    // Coinbase and Kraken quote BTC-USD: two venues of the three it now needs.
    cfg["genesis"]["markets"][0]["price_rules"]["min_sources"] = toml::Value::Integer(3);
    std::fs::write(&path, toml::to_string(&cfg).unwrap()).unwrap();
    let err = format!("{:#}", NodeConfig::load(&path).unwrap_err());
    assert!(err.contains("market 1 (BTC-USD) has 2 (coinbase, kraken) of 3"), "{err}");
}

// A production build refuses fresh-account budgets above its values at load, not only when the check
// is called, and names the budget.
#[cfg(feature = "production")]
#[test]
fn a_production_build_refuses_fresh_account_budgets_above_its_values_at_load() {
    let dir = crate::test_support::scratch_dir("production-budgets");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("node.toml");
    let load = |budgets: &str| {
        std::fs::write(&path, format!("{}{ACME}", real_providers_with(budgets))).unwrap();
        NodeConfig::load(&path)
    };
    for (budgets, key) in [
        ("shared = { per_minute = 61, burst = 120 }\nper_client = { per_minute = 12, burst = 6 }", "shared"),
        ("shared = { per_minute = 60, burst = 121 }\nper_client = { per_minute = 12, burst = 6 }", "shared"),
        ("shared = { per_minute = 60, burst = 120 }\nper_client = { per_minute = 13, burst = 6 }", "per_client"),
        ("shared = { per_minute = 3000, burst = 100 }\nper_client = { per_minute = 600, burst = 20 }", "shared"),
    ] {
        let err = format!("{:#}", load(budgets).unwrap_err());
        assert!(
            err.contains(&format!("a production build allows api.fresh_accounts.{key} at most")),
            "{budgets}: {err}"
        );
    }
    load("shared = { per_minute = 60, burst = 120 }\nper_client = { per_minute = 12, burst = 6 }").unwrap();
}

// A production build refuses request bursts above 5 seconds at load, not only when the check is
// called, and names the bucket.
#[cfg(feature = "production")]
#[test]
fn a_production_build_refuses_request_bursts_above_its_value_at_load() {
    let dir = crate::test_support::scratch_dir("production-request-bursts");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("node.toml");
    let load = |account: i64, session_key: i64| {
        let mut cfg: toml::Table = toml::from_str(&real_providers()).unwrap();
        let bursts = format!("account = {account}\nsession_key = {session_key}");
        cfg["api"]["request_bursts"] = toml::from_str::<toml::Table>(&bursts).unwrap().into();
        std::fs::write(&path, format!("{}{ACME}", toml::to_string(&cfg).unwrap())).unwrap();
        NodeConfig::load(&path)
    };
    for (account, session_key, key) in [(6, 5, "account"), (5, 6, "session_key")] {
        let err = format!("{:#}", load(account, session_key).unwrap_err());
        assert!(err.contains(&format!("api.request_bursts.{key} at most 5 seconds")), "{key}: {err}");
    }
    load(5, 5).unwrap();
}

// A secret the environment would supply is refused at load, for every field that can name one.
#[cfg(feature = "production")]
#[test]
fn a_production_build_refuses_a_secret_from_the_environment_at_load() {
    let dir = crate::test_support::scratch_dir("production-environment-secret");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("node.toml");
    let delivered = format!("{}{ACME}", real_providers());
    std::fs::write(&path, &delivered).unwrap();
    NodeConfig::load(&path).unwrap();

    let from_env =
        delivered.replace("url_secret = \"alerts_critical_url\"", "url_env = \"ENGINE_ALERTS_CRITICAL_URL\"");
    assert_ne!(from_env, delivered, "the edit must change the config");
    std::fs::write(&path, &from_env).unwrap();
    let err = format!("{:#}", NodeConfig::load(&path).unwrap_err());
    assert!(
        err.contains("reads secrets only from a delivered bundle") && err.contains("alerts.critical.url_env"),
        "{err}"
    );

    // No enclave runs a standby, so its environment is its operator's own, but the section alone
    // does not make a node one: only `--standby` does.
    let standby = "[standby]\noperator = 'https://api.operator.example'\nmirrors = []\n\
                   enclave = '0x0000000000000000000000000000000000000001'\n\
                   pq_key_id = '0x0101010101010101010101010101010101010101010101010101010101010101'\n";
    std::fs::write(&path, format!("{from_env}\n{standby}")).unwrap();
    let loaded = NodeConfig::load(&path).unwrap();
    let err = format!("{:#}", loaded.refuse_environment_secrets_on_a_node().unwrap_err());
    assert!(err.contains("reads secrets only from a delivered bundle"), "{err}");
}

// ── Helpers ──

/// The committed dev config with `section` appended.
fn with(section: &str) -> NodeConfig {
    toml::from_str(&dev_with(section)).unwrap()
}

/// The committed dev config's text with `section` appended.
fn dev_with(section: &str) -> String {
    format!("{}\n{section}", std::fs::read_to_string(DEV).unwrap())
}

/// A root certificate, PEM.
fn test_root() -> String {
    let key = rcgen::KeyPair::generate().unwrap();
    rcgen::CertificateParams::new(Vec::<String>::new()).unwrap().self_signed(&key).unwrap().pem()
}

/// `config/anvil.toml` with every provider real, as a production node runs: a configfs-tsm TEE, an
/// operator key nobody publishes, credit at latest, live venues, checkpoints, its webhook a delivered
/// secret, and no plain HTTP browser origin.
#[cfg(feature = "production")]
fn real_providers() -> String {
    real_providers_with("shared = { per_minute = 60, burst = 120 }\nper_client = { per_minute = 12, burst = 6 }")
}

/// `real_providers` with `[api.fresh_accounts]` set to `budgets`.
#[cfg(feature = "production")]
fn real_providers_with(budgets: &str) -> String {
    let anvil = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/anvil.toml");
    let mut cfg: toml::Table = toml::from_str(&std::fs::read_to_string(anvil).unwrap()).unwrap();
    let dev: toml::Table = toml::from_str(&std::fs::read_to_string(DEV).unwrap()).unwrap();
    let tee = cfg["tee"].as_table_mut().unwrap();
    tee.insert("provider".into(), "configfs_tsm".into());
    tee.remove("use_published_mock_key");
    tee.insert("processor".into(), "Genoa".into());
    let models: toml::Table = toml::from_str(crate::test_support::TEST_CPU_MODEL).unwrap();
    tee.insert("cpu_models".into(), models["tee"]["cpu_models"].clone());
    let sealing = "dir = 'keys'\n[secrets]\nlisten = '127.0.0.1:9472'";
    tee.insert("sealing".into(), toml::from_str::<toml::Table>(sealing).unwrap().into());
    cfg["alerts"]["critical"] = toml::from_str::<toml::Table>("url_secret = 'alerts_critical_url'").unwrap().into();
    cfg["api"].as_table_mut().unwrap().remove("allowed_origins");
    cfg["api"]["fresh_accounts"] = toml::from_str::<toml::Table>(budgets).unwrap().into();
    cfg["operator"]["public_key"] = crate::test_support::own_operator_key().into();
    cfg["custody"]["evm"]["finality_tag"] = "latest".into();
    let feeds = cfg["feeds"].as_table_mut().unwrap();
    feeds.insert("provider".into(), "venues".into());
    feeds.insert("venues".into(), dev["feeds"]["venues"].clone());
    let checkpoints = r#"
        rpc_url = "http://127.0.0.1:8545"
        relayer = "0x70997970C51812dc3A010C7d01b50e0d17dc79C8"
        retry_interval = "5s"
        rpc_timeout = "5s"
    "#;
    cfg.insert("checkpoints".into(), toml::from_str::<toml::Table>(checkpoints).unwrap().into());
    toml::to_string(&cfg).unwrap()
}
