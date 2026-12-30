//! The watcher's config.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::watch::WatchConfig;

/// Mints each edited config's own scratch directory, since the tests run side by side.
static NEXT: AtomicU64 = AtomicU64::new(0);

/// The dev config the repository ships.
fn dev_config() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/watch.toml")
}

#[test]
fn the_dev_config_loads_and_plain_http_to_an_operator_needs_a_mock_run() {
    WatchConfig::load(&dev_config(), true).expect("the dev config loads with --allow-mock");
    let dir = crate::test_support::scratch_dir("watch-config-http");
    std::fs::create_dir_all(&dir).unwrap();
    let text =
        std::fs::read_to_string(dev_config()).unwrap().replace("https://127.0.0.1:8080", "http://127.0.0.1:8080");
    let path = dir.join("watch.toml");
    std::fs::write(&path, text).unwrap();
    assert!(WatchConfig::load(&path, true).is_ok(), "loopback HTTP is for a mock run");
    let refused = WatchConfig::load(&path, false).unwrap_err();
    assert!(format!("{refused:#}").contains("must be https"), "refused as {refused:#}");
}

/// The dev config's text with `from` replaced by `to`.
fn edited(from: &str, to: &str) -> (PathBuf, String) {
    let text = std::fs::read_to_string(dev_config()).unwrap();
    assert!(text.contains(from), "the dev config has no {from:?}");
    let dir = crate::test_support::scratch_dir(&format!("watch-config-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    (dir.join("watch.toml"), text.replace(from, to))
}

fn refusal(from: &str, to: &str) -> String {
    let (path, text) = edited(from, to);
    std::fs::write(&path, text).unwrap();
    format!("{:#}", WatchConfig::load(&path, true).unwrap_err())
}

#[test]
fn a_config_that_cannot_page_or_cannot_follow_is_refused() {
    let unknown = refusal("\npq_key_id = ", "\nno_such_key = ");
    assert!(unknown.contains("no_such_key"), "unknown keys are refused: {unknown}");
    assert!(refusal("poll_interval = \"1s\"", "poll_interval = \"0s\"").contains("must be positive"));
    assert!(refusal("episode_quiet = \"10m\"", "episode_quiet = \"1s\"").contains("episode_quiet"));
    assert!(refusal("operators = [", "operators = []\n# [").contains("names no operator"));
    assert!(refusal("provider = \"evm\"", "provider = \"mock\"").contains("evm"));
}

#[test]
fn the_operators_ml_dsa_key_id_may_be_left_to_the_vault() {
    let (path, text) = edited("\npq_key_id = ", "\n# pq_key_id = ");
    std::fs::write(&path, text).unwrap();
    let cfg = WatchConfig::load(&path, true).expect("a config without the key id loads");
    assert_eq!(cfg.follow.pq_key_id, None, "the watcher reads the id from the vault");
}

#[test]
fn skipping_the_certificate_check_needs_a_mock_run() {
    let (path, text) = edited("danger_accept_invalid_certs = true", "danger_accept_invalid_certs = true");
    std::fs::write(&path, text).unwrap();
    assert!(WatchConfig::load(&path, true).is_ok());
    let refused = format!("{:#}", WatchConfig::load(&path, false).unwrap_err());
    assert!(refused.contains("needs --allow-mock"), "refused as {refused}");
}

#[test]
fn an_input_proof_is_optional_and_never_the_zero_address() {
    let commented = "# input_proof = \"0x0000000000000000000000000000000000000000\"";
    assert_eq!(WatchConfig::load(&dev_config(), true).unwrap().input_proof, None, "the dev config names none");
    let zero = refusal(commented, "input_proof = \"0x0000000000000000000000000000000000000000\"");
    assert!(zero.contains("input_proof is the zero address"), "refused as {zero}");
    let (path, text) = edited(commented, "input_proof = \"0x00000000000000000000000000000000000000f1\"");
    std::fs::write(&path, text).unwrap();
    let named = WatchConfig::load(&path, true).expect("a named input proof loads").input_proof;
    assert_eq!(named, Some(alloy::primitives::address!("0x00000000000000000000000000000000000000f1")));
}

/// The dev config with a `[prove]` section whose client route has `listen` as its settings, and the poll interval
/// `poll`.
fn with_route(listen: &str, poll: &str) -> PathBuf {
    let text = std::fs::read_to_string(dev_config()).unwrap().replace("poll_interval = \"1s\"", poll);
    let dir = crate::test_support::scratch_dir(&format!("watch-config-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    let prove = "\n[prove]\nfault_proof = \"0x00000000000000000000000000000000000000f1\"\nkey_file = \"data/watch-key\"\n\
                 recipient = \"0x00000000000000000000000000000000000000f2\"\nmin_balance = \"0.05\"\n\
                 [prove.client]\nanswers = \"data/client.jsonl\"\n[prove.client.listen]\naddress = \"127.0.0.1:0\"\n\
                 certificate = \"data/cert.pem\"\nkey = \"data/key.pem\"\n";
    let path = dir.join("watch.toml");
    std::fs::write(&path, format!("{text}{prove}{listen}")).unwrap();
    path
}

fn listen_refusal(listen: &str, poll: &str, mock: bool) -> String {
    format!("{:#}", WatchConfig::load(&with_route(listen, poll), mock).unwrap_err())
}

#[test]
fn a_clients_route_loads_with_its_defaults_and_refuses_settings_the_poll_cannot_serve() {
    let loaded = WatchConfig::load(&with_route("", "poll_interval = \"5s\""), true).expect("the defaults load");
    let listen = loaded.prove.unwrap().client.unwrap().listen.unwrap();
    assert_eq!((listen.requests_per_minute, listen.bytes_per_minute, listen.max_body_bytes), (10, 262_144, 65_536));
    assert_eq!(
        (listen.total_bytes_per_minute, listen.chain_reads_per_minute, listen.stored_per_minute),
        (4_194_304, 36, 120)
    );
    assert_eq!(listen.max_file_bytes, 1 << 30);

    let five = "poll_interval = \"5s\"";
    // 16 lines a poll, every 5 s, is 192 a minute; every 30 s it is 32.
    assert!(WatchConfig::load(&with_route("stored_per_minute = 192\n", five), true).is_ok(), "the poll reads 192");
    assert!(listen_refusal("stored_per_minute = 193\n", five, true).contains("more than a poll reads"));
    assert!(listen_refusal("", "poll_interval = \"30s\"", true).contains("more than a poll reads"));
    assert!(listen_refusal("bytes_per_minute = 1000\n", five, true).contains("at least max_body_bytes"));
    assert!(listen_refusal("total_bytes_per_minute = 1000\n", five, true).contains("at least max_body_bytes"));
    assert!(listen_refusal("max_body_bytes = 65537\n", five, true).contains("max_body_bytes must be from 1"));
    assert!(listen_refusal("chain_reads_per_minute = 3\n", five, true).contains("must be at least 4"));
    for zero in ["requests_per_minute", "stored_per_minute", "max_file_bytes"] {
        assert!(listen_refusal(&format!("{zero} = 0\n"), five, true).contains("must be non-zero"), "{zero}");
    }
    assert!(listen_refusal("allowed_origins = [\"console.example.com\"]\n", five, true).contains("not an origin"));
    for bad in
        ["https://a.example/path", "https://Console.example.com", "https://a.example?env=prod", "https://a.example#f"]
            .into_iter()
            .chain([
                "https://user@a.example",
                "https://a b.example",
                "https://",
                "https://a.example:443",
                "http://a.example:80",
            ])
    {
        let refused = listen_refusal(&format!("allowed_origins = [\"{bad}\"]\n"), five, true);
        assert!(refused.contains("not an origin"), "{bad}: {refused}");
    }
    let good = "allowed_origins = [\"https://console.example.com\", \"http://localhost:3000\", \"https://[::1]:8443\", \
                \"http://a.example:443\", \"https://a.example:80\"]\n";
    assert!(WatchConfig::load(&with_route(good, five), true).is_ok());
}

#[test]
fn a_clients_route_behind_a_proxy_trusts_only_ranges_a_proxy_can_have() {
    let five = "poll_interval = \"5s\"";
    let proxy = |range: &str| format!("[prove.client.listen.proxy_protocol]\ntrusted = [\"{range}\"]\n");
    assert!(WatchConfig::load(&with_route(&proxy("10.0.0.0/24"), five), true).is_ok());
    assert!(listen_refusal(&proxy("0.0.0.0/0"), five, true).contains("must not list every address"));
    assert!(listen_refusal(&proxy("::ffff:10.0.0.0/120"), five, true).contains("IPv4-mapped"));
    assert!(WatchConfig::load(&with_route(&proxy("127.0.0.0/8"), five), true).is_ok(), "a mock run may trust loopback");
}

#[test]
fn a_run_without_a_mock_trusts_no_proxy_range_that_holds_loopback_or_is_wider_than_a_proxys() {
    use std::time::Duration;

    use crate::config::ProxyProtocolSection;
    let five = "poll_interval = \"5s\"";
    let route = |range: &str| {
        let listen = format!("[prove.client.listen.proxy_protocol]\ntrusted = [\"{range}\"]\n");
        WatchConfig::load(&with_route(&listen, five), true).unwrap().prove.unwrap().client.unwrap().listen.unwrap()
    };
    let poll = Duration::from_secs(5);
    assert!(route("10.0.0.0/24").validate_for(false, poll).is_ok());
    let loopback = format!("{:#}", route("127.0.0.0/8").validate_for(false, poll).unwrap_err());
    assert!(loopback.contains("trusts no loopback range"), "{loopback}");
    let wide = format!("{:#}", route("10.0.0.0/4").validate_for(false, poll).unwrap_err());
    assert!(wide.contains("no range wider than /8"), "{wide}");
    assert!(route("127.0.0.0/8").validate_for(true, poll).is_ok(), "a mock run may trust loopback");
    // The records a route may store are bounded by what a poll reads.
    let slow = route("10.0.0.0/24").validate_for(true, Duration::from_secs(30)).unwrap_err();
    assert!(format!("{slow:#}").contains("more than a poll reads"), "{slow:#}");
    // The ranges alone, as the trading server checks them.
    let range = |range: &str| ProxyProtocolSection { trusted: vec![range.parse().unwrap()] };
    let section = "prove.client.listen.proxy_protocol";
    assert!(range("10.0.0.0/24").refuse_unsafe_in(section).is_ok());
    assert!(format!("{:#}", range("127.0.0.0/8").refuse_unsafe_in(section).unwrap_err()).contains(section));
}

/// The dispute's cloud prover takes its key from a file. A delivered secret is rejected, since the watcher has none.
#[test]
fn the_cloud_provers_key_comes_from_a_file() {
    let load = |credentials: &str| {
        let dispute = format!(
            "\n[dispute]\ncontract = \"0x00000000000000000000000000000000000000f2\"\n\
             key_file = \"data/watch-dispute.key\"\n\
             [dispute.prover]\nbackend = \"cloud\"\nproject = \"p\"\nbucket = \"b\"\n\
             credentials = {credentials}\ninstance_service_account = \"i@p.iam.gserviceaccount.com\"\n\
             work_dir = \"w\"\nname_prefix = \"watcher-dev\"\n[[dispute.prover.images]]\n\
             program = \"0x9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a\"\n\
             image = \"r/prover@sha256:aa\"\n\
             [[dispute.prover.placements]]\nzone = \"z\"\nmachine_type = \"c3-standard-88\"\nhourly_usd = 4.6\n"
        );
        let (path, text) = edited("\npq_key_id = ", "\npq_key_id = ");
        std::fs::write(&path, format!("{text}{dispute}")).unwrap();
        WatchConfig::load(&path, true)
    };
    load("{ file = \"data/prover-key.json\" }").expect("a key from a file loads");
    let refused = format!("{:#}", load("{ secret = \"gcp_prover\" }").unwrap_err());
    assert!(refused.contains("must name a file"), "refused as {refused}");
}
