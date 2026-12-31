//! The short form of the watcher's config, built over a release's node configurations. The tests cover the deployment
//! that the short form reads from the configurations, and the configurations it rejects. They also cover the account
//! that a watcher that proves submits from, and what `--check` prints.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use alloy::primitives::{Address, U256, address};

use crate::watch::WatchConfig;
use crate::watch::short::{check, resolve};

/// Mints each test's own scratch directory, since the tests run side by side.
static NEXT: AtomicU64 = AtomicU64::new(0);
/// The vault of the deployment the tests watch.
const VAULT: Address = address!("1111111111111111111111111111111111111111");
/// Another deployment's vault, on the same chain.
const OTHER_VAULT: Address = address!("9999999999999999999999999999999999999999");
/// The deployment's LogHeads, input proof, Availability and FaultProof contracts.
const LOG_HEADS: Address = address!("7777777777777777777777777777777777777777");
const INPUT_PROOF: Address = address!("6666666666666666666666666666666666666666");
const AVAILABILITY: Address = address!("5555555555555555555555555555555555555555");
const FAULT_PROOF: Address = address!("8888888888888888888888888888888888888888");
/// The `ReplayDispute` game that a config written in full specifies in its `[dispute]` section.
const REPLAY_DISPUTE: Address = address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
/// Anvil's first published test key (`config/test-keys.toml`) and its address.
const TEST_KEY: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
const TEST_ACCOUNT: Address = address!("f39Fd6e51aad88F6F4ce6aB8827279cffFb92266");
/// Anvil's second published test key and its address.
const SECOND_TEST_KEY: &str = "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d";
const SECOND_TEST_ACCOUNT: Address = address!("70997970C51812dc3A010C7d01b50e0d17dc79C8");
/// A cloud prover in the form of a watcher's `[dispute.prover]`, with its key in a file.
const CLOUD_PROVER: &str = r#"
[dispute.prover]
backend = "cloud"
project = "watcher-prover"
bucket = "watcher-prover-bucket"
credentials = { file = "prover-key.json" }
instance_service_account = "prover-instance@watcher-prover.iam.gserviceaccount.com"
work_dir = "data/prover"
name_prefix = "watcher-a"

[[dispute.prover.images]]
program = "0x9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a"
image = "registry.example/prover/engine-prover@sha256:aa"

[[dispute.prover.placements]]
zone = "us-central1-a"
machine_type = "c3-standard-88"
hourly_usd = 4.6
"#;
/// A short config's three providers and Critical route.
const PROVIDERS_AND_ALERTS: &str = r#"
providers = [
  { name = "a", rpc_url = "https://a.example/rpc" },
  { name = "b", rpc_url = "https://b.example/rpc" },
  { name = "c", rpc_url = "https://c.example/rpc" },
]
[alerts]
critical = { url_env = "WATCH_CRITICAL_URL" }
"#;

#[test]
fn a_short_config_takes_its_deployment_from_the_release() {
    let release = Release::new();
    release.write("production.toml", &node_config(VAULT, "a.example", &contracts(true)));
    release.write("member.toml", &node_config(VAULT, "b.example", ""));
    release.write("elsewhere.toml", &node_config(OTHER_VAULT, "c.example", &contracts(true)));
    let cfg = release.resolve(PROVIDERS_AND_ALERTS).expect("the short config resolves");

    assert_eq!((cfg.custody.chain_id, cfg.custody.vault.parse::<Address>().unwrap()), (42_161, VAULT));
    // The release's members in file name order, and none of another vault's.
    assert_eq!(cfg.follow.operators, ["https://b.example", "https://a.example"]);
    assert_eq!(cfg.follow.bucket.as_deref(), Some("https://archive.a.example"));
    assert_eq!(cfg.follow.pq_key_id, None, "the operators' key is read from the vault");
    assert!(cfg.follow.mirrors.is_empty() && !cfg.follow.danger_accept_invalid_certs);
    assert_eq!((cfg.log_heads, cfg.input_proof), (LOG_HEADS, Some(INPUT_PROOF)));
    let availability = cfg.availability.as_ref().expect("the deployment's Availability contract is held to");
    assert_eq!((availability.contract, availability.grace), (AVAILABILITY, Duration::from_secs(300)));
    assert!(availability.challenger.is_none(), "the short form bonds no challenge");
    assert!(availability.responder.is_none(), "the short form answers no challenge");
    let evm = cfg.custody.evm.as_ref().unwrap();
    let names: Vec<&str> = evm.providers.iter().map(|provider| provider.name.as_str()).collect();
    assert_eq!(names, ["a", "b", "c"], "the user's providers replace the release's");
    assert_eq!(evm.start_block, 1_234, "the release's own scan start");
    assert!(cfg.prove.is_none() && cfg.dispute.is_none() && cfg.vote.is_none());
    assert_eq!(
        (cfg.data_dir.as_path(), cfg.alerts.outbox.dir.as_path()),
        (Path::new("data"), Path::new("data/alerts"))
    );
    assert_eq!(cfg.metrics.listen, "127.0.0.1:9465".parse().unwrap());
    assert_eq!(cfg.alerts.critical.as_ref().and_then(|route| route.url_env.as_deref()), Some("WATCH_CRITICAL_URL"));
    assert!(cfg.alerts.warning.is_none());
}

#[test]
fn any_member_names_its_deployment_and_production_is_the_default() {
    let release = Release::new();
    release.write("staging.toml", &node_config(VAULT, "a.example", &contracts(false)));
    release.write("staging-b.toml", &node_config(VAULT, "b.example", &contracts(false)));
    let named = release.resolve(&format!("deployment = \"staging-b\"\n{PROVIDERS_AND_ALERTS}")).unwrap();
    assert_eq!(named.follow.operators, ["https://b.example", "https://a.example"]);
    assert_eq!((named.input_proof, named.availability.is_none(), named.follow.bucket), (None, true, None));
    let pinned = format!("deployment = \"staging\"\npq_key_id = \"0x{}\"\n{PROVIDERS_AND_ALERTS}", "ab".repeat(32));
    let pinned = release.resolve(&pinned).unwrap();
    assert_eq!(pinned.follow.pq_key_id, Some(alloy::primitives::B256::repeat_byte(0xab)), "the given key id is kept");
    let refused = release.resolve(PROVIDERS_AND_ALERTS).unwrap_err();
    let message = format!("{refused:#}");
    assert!(
        message.contains("holds no production.toml; it holds staging-b.toml, staging.toml"),
        "refused as {message}"
    );
}

#[test]
fn a_key_proves_to_the_deployments_fault_proof_with_rewards_to_its_account() {
    let release = Release::new();
    release.write("production.toml", &node_config(VAULT, "a.example", &contracts(true)));
    let key = release.write("watcher.key", TEST_KEY);
    let prove = format!("{PROVIDERS_AND_ALERTS}\n[prove]\nkey_file = \"{}\"\n", key.display());
    let cfg = release.resolve(&prove).expect("a key proves");
    let section = cfg.prove.as_ref().expect("[prove] is built");
    assert_eq!(
        (section.fault_proof, section.recipient, section.key_file.as_path()),
        (FAULT_PROOF, TEST_ACCOUNT, &*key)
    );
    assert_eq!(section.min_balance, U256::from(50_000_000_000_000_000u64), "0.05 ether");
    assert!(section.client.is_none());

    let elsewhere = format!("{prove}recipient = \"{OTHER_VAULT}\"\nmin_balance = \"0.01\"\n");
    let section = release.resolve(&elsewhere).unwrap().prove.unwrap();
    assert_eq!((section.recipient, section.min_balance), (OTHER_VAULT, U256::from(10_000_000_000_000_000u64)));
}

#[test]
fn a_key_is_refused_where_the_deployment_names_no_fault_proof_or_the_file_holds_no_key() {
    let release = Release::new();
    release.write("production.toml", &node_config(VAULT, "a.example", &contracts(false)));
    let key = release.write("watcher.key", TEST_KEY);
    let prove = format!("{PROVIDERS_AND_ALERTS}\n[prove]\nkey_file = \"{}\"\n", key.display());
    assert_refused(release.resolve(&prove), "production.toml names no FaultProof contract");

    release.write("production.toml", &node_config(VAULT, "a.example", &contracts(true)));
    release.write("watcher.key", "not a key");
    assert_refused(release.resolve(&prove), "does not hold a secp256k1 private key in hex");
}

#[test]
fn a_deployment_whose_configurations_mark_a_value_to_set_or_name_no_domain_is_refused() {
    let release = Release::new();
    release.write("production.toml", &node_config(VAULT, "a.example", &contracts(true)));
    // A marker in another deployment's configuration does not matter.
    let marked = node_config(OTHER_VAULT, "c.example", "").replace("start_block = 1234", "start_block = 1 # REPLACE");
    release.write("elsewhere.toml", &marked);
    release.resolve(PROVIDERS_AND_ALERTS).expect("the deployment's own configurations carry no marker");

    let member = node_config(VAULT, "b.example", "").replace("chain_id = 42161", "chain_id = 42161 # OWNER: the chain");
    release.write("member.toml", &member);
    assert_refused(release.resolve(PROVIDERS_AND_ALERTS), "member.toml still marks a value to set at line");

    release.write("member.toml", &node_config(VAULT, "b.example", "").replace(&acme("b.example"), ""));
    assert_refused(release.resolve(PROVIDERS_AND_ALERTS), "member.toml names no [api.tls.acme] domain");
}

#[test]
fn a_second_key_challenges_on_the_deployments_availability_contract() {
    let release = Release::new();
    release.write("production.toml", &node_config(VAULT, "a.example", &contracts(true)));
    let key = release.write("watcher.key", TEST_KEY);
    let challenge = format!("{PROVIDERS_AND_ALERTS}\n[challenge]\nkey_file = \"{}\"\n", key.display());
    let cfg = release.resolve(&challenge).expect("a challenger is accepted");
    let availability = cfg.availability.expect("the deployment's Availability contract");
    let challenger = availability.challenger.expect("the second account challenges");
    assert_eq!((availability.contract, challenger.key_file.as_path()), (AVAILABILITY, &*key));

    release.write("production.toml", &node_config(VAULT, "a.example", &contracts(false)));
    assert_refused(release.resolve(&challenge), "production.toml names no [availability] contract for [challenge]");
}

#[test]
fn a_third_key_answers_challenges_on_the_deployments_availability_contract() {
    let release = Release::new();
    release.write("production.toml", &node_config(VAULT, "a.example", &contracts(true)));
    let key = release.write("responder.key", SECOND_TEST_KEY);
    let respond = format!("{PROVIDERS_AND_ALERTS}\n[respond]\nkey_file = \"{}\"\n", key.display());
    let cfg = release.resolve(&respond).expect("a responder is accepted");
    let env = |var: &str| (var == "WATCH_CRITICAL_URL").then(|| "https://hooks.example/critical".to_owned());
    let printed = check(&cfg, false, env).expect("the check passes");
    let line = format!("availability answers: from {SECOND_TEST_ACCOUNT}");
    assert!(printed.lines().any(|printed| printed == line), "no line {line:?} in\n{printed}");
    let availability = cfg.availability.expect("the deployment's Availability contract");
    let responder = availability.responder.expect("the third account answers");
    assert_eq!((availability.contract, responder.key_file.as_path()), (AVAILABILITY, &*key));

    let shared = format!("{respond}[challenge]\nkey_file = \"{}\"\n", key.display());
    let shared = check(&release.resolve(&shared).unwrap(), false, env).unwrap_err();
    assert!(
        format!("{shared:#}").contains("[availability.responder] names the account [availability.challenger] sends"),
        "{shared:#}"
    );

    release.write("production.toml", &node_config(VAULT, "a.example", &contracts(false)));
    assert_refused(release.resolve(&respond), "production.toml names no [availability] contract for [respond]");
}

#[test]
fn a_configuration_with_no_log_heads_or_custody_chain_is_refused() {
    let release = Release::new();
    release.write("production.toml", &node_config(VAULT, "a.example", ""));
    assert_refused(release.resolve(PROVIDERS_AND_ALERTS), "production.toml names no [log_heads] section");

    let chainless = node_config(VAULT, "a.example", &contracts(false));
    let start = chainless.find("[custody.evm]").unwrap();
    let end = chainless.find("[log_heads]").unwrap();
    release.write("production.toml", &format!("{}{}", &chainless[..start], &chainless[end..]));
    assert_refused(release.resolve(PROVIDERS_AND_ALERTS), "production.toml names no [custody.evm] section");
}

#[test]
fn a_renamed_key_in_a_section_the_watcher_reads_fails_the_read() {
    let release = Release::new();
    let renamed = node_config(VAULT, "a.example", &contracts(true)).replace("input_proof =", "inputs_proof =");
    release.write("production.toml", &renamed);
    assert_refused(release.resolve(PROVIDERS_AND_ALERTS), "unknown field `inputs_proof`");
}

#[test]
fn the_built_config_is_checked_as_a_config_written_in_full() {
    let release = Release::new();
    release.write("production.toml", &node_config(VAULT, "a.example", &contracts(true)));
    let two = PROVIDERS_AND_ALERTS.replace("  { name = \"c\", rpc_url = \"https://c.example/rpc\" },\n", "");
    assert_refused(release.resolve(&two), "custody.evm.providers");
    let typed = format!("poll_interval = \"1s\"\n{PROVIDERS_AND_ALERTS}");
    assert_refused(release.resolve(&typed), "unknown field `poll_interval`");
    let dev = format!("danger_accept_invalid_certs = true\n{PROVIDERS_AND_ALERTS}");
    assert_refused(release.resolve(&dev), "danger_accept_invalid_certs needs --allow-mock");
    assert!(release.resolve_mock(&dev).unwrap().follow.danger_accept_invalid_certs);
}

#[test]
fn every_configuration_of_the_repositorys_release_resolves_or_marks_a_value_to_set() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/release");
    let release = Release::new();
    let mut resolved = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let short = release.write("watcher.toml", &format!("deployment = \"{name}\"\n{PROVIDERS_AND_ALERTS}"));
        match resolve(&short, &dir, false) {
            Ok(cfg) => {
                resolved += 1;
                let text = std::fs::read_to_string(&path).unwrap();
                assert!(text.contains(&format!("vault = \"{}\"", cfg.custody.vault)), "{name} gives its own vault");
                assert!(cfg.follow.operators.iter().all(|origin| origin.starts_with("https://")), "{name}");
            }
            Err(e) => assert!(format!("{e:#}").contains("still marks a value to set"), "{name} refused as {e:#}"),
        }
    }
    assert!(resolved > 0, "no configuration of config/release resolves");
}

#[test]
fn the_check_names_what_the_watcher_watches_and_where_it_pages() {
    let release = Release::new();
    release.write("production.toml", &node_config(VAULT, "a.example", &contracts(true)));
    let key = release.write("watcher.key", TEST_KEY);
    let cfg = release.resolve(&format!("{PROVIDERS_AND_ALERTS}\n[prove]\nkey_file = \"{}\"\n", key.display())).unwrap();
    let env = |var: &str| (var == "WATCH_CRITICAL_URL").then(|| "https://hooks.example/critical".to_owned());
    let printed = check(&cfg, false, env).expect("the check passes");
    for line in [
        format!("chain 42161, vault {VAULT}"),
        "operators: https://a.example".to_owned(),
        "archive bucket: https://archive.a.example".to_owned(),
        "operators' ML-DSA-65 key id: read from the vault".to_owned(),
        format!("proving: to FaultProof {FAULT_PROOF} from {TEST_ACCOUNT}, rewards to {TEST_ACCOUNT}"),
        "availability challenges: off".to_owned(),
        "availability answers: off".to_owned(),
        "replay disputes: off".to_owned(),
        "alerts: Critical through WATCH_CRITICAL_URL, Warning through none".to_owned(),
    ] {
        assert!(printed.lines().any(|printed| printed == line), "no line {line:?} in\n{printed}");
    }
    let shared = format!(
        "{PROVIDERS_AND_ALERTS}\n[prove]\nkey_file = \"{0}\"\n[challenge]\nkey_file = \"{0}\"\n",
        key.display()
    );
    let shared = check(&release.resolve(&shared).unwrap(), false, env).unwrap_err();
    assert!(
        format!("{shared:#}").contains("[availability.challenger] names the account [prove] sends from"),
        "{shared:#}"
    );

    let unset = check(&cfg, true, |_| None).unwrap_err();
    assert!(format!("{unset:#}").contains("alerts.critical"), "a route whose variable is unset is refused: {unset:#}");

    let unrouted =
        release.resolve_mock(&PROVIDERS_AND_ALERTS.replace("critical = { url_env = \"WATCH_CRITICAL_URL\" }", ""));
    let unrouted = unrouted.expect("a mock run may name no Critical route");
    let refused = check(&unrouted, false, |_| None).unwrap_err();
    assert!(format!("{refused:#}").contains("no alerts.critical webhook"), "refused as {refused:#}");
    check(&unrouted, true, |_| None).expect("a mock run needs no Critical route");
}

#[test]
fn the_check_names_a_full_configs_replay_dispute_account() {
    let release = Release::new();
    release.write("production.toml", &node_config(VAULT, "a.example", &contracts(true)));
    let key = release.write("disputer.key", SECOND_TEST_KEY);
    let mut cfg = release.resolve(PROVIDERS_AND_ALERTS).unwrap();
    let env = |var: &str| (var == "WATCH_CRITICAL_URL").then(|| "https://hooks.example/critical".to_owned());
    for (defend, said) in [(true, "defending"), (false, "not defending")] {
        cfg.dispute = Some(crate::watch::dispute::DisputeWatch {
            contract: REPLAY_DISPUTE,
            key_file: key.clone(),
            defend,
            prover: None,
            stand_in_prover_key_file: None,
        });
        let printed = check(&cfg, false, env).expect("the check passes");
        for line in [
            "proving: off".to_owned(),
            "availability challenges: off".to_owned(),
            format!("replay disputes: on {REPLAY_DISPUTE} from {SECOND_TEST_ACCOUNT}, {said}, proving no last step"),
        ] {
            assert!(printed.lines().any(|printed| printed == line), "no line {line:?} in\n{printed}");
        }
    }
    // A watcher with the release's prover says that it proves the games' last steps.
    let prover = crate::config::ProverSection::Local(crate::config::LocalProver {
        engine_guest: release.write("engine-guest", ""),
        guests: vec![release.write("guest", "")],
        work_dir: "prover".into(),
        at_once: std::num::NonZeroUsize::MIN,
    });
    cfg.dispute.as_mut().unwrap().prover = Some(prover);
    let printed = check(&cfg, false, env).expect("the check passes");
    let line = format!(
        "replay disputes: on {REPLAY_DISPUTE} from {SECOND_TEST_ACCOUNT}, not defending, proving last steps on this machine"
    );
    assert!(printed.lines().any(|printed| printed == line), "no line {line:?} in\n{printed}");
}

/// `[dispute]` plays the deployment's `ReplayDispute` game from an account that no other section uses, and proves the
/// games' last steps with the prover that the section sets. The check says so. The watcher rejects the section for a
/// deployment that names no `ReplayDispute` game.
#[test]
fn a_dispute_plays_the_deployments_replay_dispute_game_with_its_prover() {
    let release = Release::new();
    let game = replay_dispute();
    release.write("production.toml", &node_config(VAULT, "a.example", &format!("{}{game}", contracts(true))));
    let dispute = release.dispute();
    let cfg = release.resolve(&dispute).expect("a dispute is accepted");
    let played = cfg.dispute.as_ref().expect("the watcher plays the replay dispute game");
    let key = release.dir.join("disputer.key");
    assert_eq!((played.contract, played.key_file.as_path(), played.defend), (REPLAY_DISPUTE, &*key, false));
    assert!(matches!(played.prover, Some(crate::config::ProverSection::Cloud(_))), "{:?}", played.prover);
    let env = |var: &str| (var == "WATCH_CRITICAL_URL").then(|| "https://hooks.example/critical".to_owned());
    let printed = check(&cfg, false, env).expect("the check passes");
    let line = format!(
        "replay disputes: on {REPLAY_DISPUTE} from {SECOND_TEST_ACCOUNT}, not defending, proving last steps on cloud instances"
    );
    assert!(printed.lines().any(|printed| printed == line), "no line {line:?} in\n{printed}");

    let defending = dispute.replace("[dispute]\n", "[dispute]\ndefend = true\n");
    assert!(release.resolve(&defending).unwrap().dispute.unwrap().defend, "defend = true defends");

    release.write("production.toml", &node_config(VAULT, "a.example", &contracts(true)));
    assert_refused(
        release.resolve(&dispute),
        "production.toml names no [replay_dispute] contract for [dispute] to play",
    );
}

/// The check reads the files that the dispute's prover reads at its start. A cloud prover's key file that is missing,
/// or that holds no usable key, fails the check without quoting the file. So does a local prover's missing guest.
#[test]
fn the_check_reads_the_files_the_dispute_prover_starts_with() {
    let release = Release::new();
    let game = replay_dispute();
    release.write("production.toml", &node_config(VAULT, "a.example", &format!("{}{game}", contracts(true))));
    let mut cfg = release.resolve(&release.dispute()).expect("a dispute is accepted");
    let env = |var: &str| (var == "WATCH_CRITICAL_URL").then(|| "https://hooks.example/critical".to_owned());
    check(&cfg, false, env).expect("a usable key passes the check");

    std::fs::remove_file(release.dir.join("release").join("prover-key.json")).unwrap();
    let missing = format!("{:#}", check(&cfg, false, env).unwrap_err());
    assert!(missing.contains("reading the service account key"), "{missing}");
    release.write("prover-key.json", r#"{ "private_key": "SECRET-PEM-BODY" }"#);
    let unusable = format!("{:#}", check(&cfg, false, env).unwrap_err());
    assert!(unusable.contains("is not a JSON object with client_email"), "{unusable}");
    assert!(!unusable.contains("SECRET-PEM-BODY"), "the message quotes the key: {unusable}");

    let missing_guest = release.dir.join("no-guest");
    cfg.dispute.as_mut().unwrap().prover = Some(crate::config::ProverSection::Local(crate::config::LocalProver {
        engine_guest: release.write("engine-guest", ""),
        guests: vec![missing_guest.clone()],
        work_dir: "prover".into(),
        at_once: std::num::NonZeroUsize::MIN,
    }));
    let refused = format!("{:#}", check(&cfg, false, env).unwrap_err());
    assert!(refused.contains(&format!("reads {}, which is no file", missing_guest.display())), "{refused}");
}

/// A release's `[replay_dispute]` is read as the node's own section, so a renamed key or a missing one fails the read,
/// whether or not the short config sets `[dispute]`.
#[test]
fn a_releases_replay_dispute_section_with_an_unknown_or_missing_key_fails_the_read() {
    let release = Release::new();
    let dispute = release.dispute();
    let contract = format!("contract = \"{REPLAY_DISPUTE}\"\n");
    for (section, refused) in [
        (replay_dispute().replace("relayer =", "relayers ="), "unknown field `relayers`"),
        (format!("{}poll_interva = \"5s\"\n", replay_dispute()), "unknown field `poll_interva`"),
        (replay_dispute().replace(&contract, ""), "missing field `contract`"),
    ] {
        release.write("production.toml", &node_config(VAULT, "a.example", &format!("{}{section}", contracts(true))));
        assert_refused(release.resolve(PROVIDERS_AND_ALERTS), refused);
        assert_refused(release.resolve(&dispute), refused);
    }
}

// ── Helpers ──

/// A release's directory of node configurations, beside the short config and key the tests write.
struct Release {
    dir: PathBuf,
}

impl Release {
    /// An empty scratch directory of the test's own.
    fn new() -> Self {
        let dir = crate::test_support::scratch_dir(&format!("watch-short-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(dir.join("release")).unwrap();
        Self { dir }
    }

    /// Writes `text` to `name`: into the release when it is a node configuration, beside it otherwise.
    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = match name {
            "watcher.toml" | "watcher.key" | "disputer.key" => self.dir.join(name),
            _ => self.dir.join("release").join(name),
        };
        std::fs::write(&path, text).unwrap();
        path
    }

    /// The config the short config `text` builds over the release.
    fn resolve(&self, text: &str) -> anyhow::Result<WatchConfig> {
        resolve(&self.write("watcher.toml", text), &self.dir.join("release"), false)
    }

    /// Returns a short config that plays the replay dispute game from the second test account, with a cloud prover whose
    /// key file, `prover-key.json` in the release's directory, holds a usable key.
    fn dispute(&self) -> String {
        let key = self.write("disputer.key", SECOND_TEST_KEY);
        let (_, json) = crate::dispute::prove::cloud::stand_in::service_key("https://oauth2.example/token");
        let prover_key = self.write("prover-key.json", &String::from_utf8(json).unwrap());
        let prover = CLOUD_PROVER.replace("\"prover-key.json\"", &format!("\"{}\"", prover_key.display()));
        format!("{PROVIDERS_AND_ALERTS}\n[dispute]\nkey_file = \"{}\"\n{prover}", key.display())
    }

    /// `resolve`, as with `--allow-mock`.
    fn resolve_mock(&self, text: &str) -> anyhow::Result<WatchConfig> {
        resolve(&self.write("watcher.toml", text), &self.dir.join("release"), true)
    }
}

/// A release configuration's `[replay_dispute]` section, which names the deployment's `ReplayDispute` game.
fn replay_dispute() -> String {
    format!(
        "[replay_dispute]\ncontract = \"{REPLAY_DISPUTE}\"\nrelayer = \"0x9191919191919191919191919191919191919191\"\n"
    )
}

/// Asserts `result` failed with an error naming `expected`.
fn assert_refused(result: anyhow::Result<WatchConfig>, expected: &str) {
    match result {
        Ok(_) => panic!("built, though it should be refused for {expected:?}"),
        Err(e) => assert!(format!("{e:#}").contains(expected), "refused as {e:#}, not for {expected:?}"),
    }
}

/// The sections that name the deployment's contracts and archive, with the `FaultProof` contract and the archive
/// when `fault_proof` is set.
fn contracts(fault_proof: bool) -> String {
    let mut text =
        format!("[log_heads]\ncontract = \"{LOG_HEADS}\"\nrelayer = \"0x4444444444444444444444444444444444444444\"\n");
    if fault_proof {
        text += &format!(
            "[checkpoints]\nrpc_url = \"https://arb.example/rpc\"\n\
             relayer = \"0x5555555555555555555555555555555555555555\"\n\
             retry_interval = \"2s\"\nrpc_timeout = \"5s\"\ninput_proof = \"{INPUT_PROOF}\"\n\
             [availability]\ncontract = \"{AVAILABILITY}\"\nrelayer = \"0x6666666666666666666666666666666666666666\"\n\
             [archive]\nendpoint = \"https://r2.example\"\nbucket = \"engine-log\"\nregion = \"auto\"\n\
             public_url = \"https://archive.a.example\"\naccess_key_id_secret = \"archive_access_key_id\"\n\
             secret_access_key_secret = \"archive_secret_access_key\"\n\
             [custody.evm.staking]\ncontract = \"0x3333333333333333333333333333333333333333\"\n\
             cursor_path = \"/data/staking-cursor.json\"\n\
             [custody.evm.staking.registry]\ncontract = \"0x2222222222222222222222222222222222222222\"\n\
             [custody.evm.staking.registry.fault_proof]\ncontract = \"{FAULT_PROOF}\"\n\
             penalty = {{ initial_bps = 5000, decay = \"30d\" }}\n"
        );
    }
    text
}

/// The `[api.tls.acme]` section of a configuration whose API is at `domain`.
fn acme(domain: &str) -> String {
    format!(
        "[api.tls.acme]\ndomain = \"{domain}\"\ndirectory_url = \"https://acme.example/directory\"\n\
         contact = \"mailto:acme@example.com\"\n"
    )
}

/// A release's node configuration in the parts the watcher reads, on Arbitrum One's chain id, for `vault`, its API
/// at `domain`, followed by `extra`.
fn node_config(vault: Address, domain: &str, extra: &str) -> String {
    let acme = acme(domain);
    format!(
        r#"[node]
listen = "0.0.0.0:8080"

{acme}
[custody]
provider = "evm"
chain_id = 42161
vault = "{vault}"

[custody.evm]
providers = [{{ name = "release", rpc_url = "https://arb.example/{{alchemy}}" }}]
usdc = "0x2222222222222222222222222222222222222222"
minter = "0xdddddddddddddddddddddddddddddddddddddddd"
finality_tag = "safe"
withdrawal_finality_tag = "finalized"
confirmations = 2
start_block = 1234
max_block_range = 1000
poll_interval = "1s"
rpc_timeout = "5s"
stall_critical_after = "5m"
finality_stalled_after = "5m"
cursor_path = "/data/custody-cursor.json"

{extra}"#
    )
}
