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
fn the_operators_ml_dsa_key_is_required() {
    let unnamed = refusal("\npq_key_id = ", "\n# pq_key_id = ");
    assert!(unnamed.contains("missing field `pq_key_id`"), "refused as {unnamed}");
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
