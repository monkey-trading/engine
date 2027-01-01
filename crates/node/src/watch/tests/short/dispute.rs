//! The short config's `[dispute]` and the release's `[replay_dispute]` section: the game the watcher plays, the prover
//! that proves its last steps, and what `--check` reads and prints of them.

use super::*;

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

/// A release configuration's `[replay_dispute]` section, which names the deployment's `ReplayDispute` game.
fn replay_dispute() -> String {
    format!(
        "[replay_dispute]\ncontract = \"{REPLAY_DISPUTE}\"\nrelayer = \"0x9191919191919191919191919191919191919191\"\n"
    )
}

impl Release {
    /// Returns a short config that plays the replay dispute game from the second test account, with a cloud prover whose
    /// key file, `prover-key.json` in the release's directory, holds a usable key.
    fn dispute(&self) -> String {
        let key = self.write("disputer.key", SECOND_TEST_KEY);
        let (_, json) = crate::dispute::prove::cloud::stand_in::service_key("https://oauth2.example/token");
        let prover_key = self.write("prover-key.json", &String::from_utf8(json).unwrap());
        let prover = CLOUD_PROVER.replace("\"prover-key.json\"", &format!("\"{}\"", prover_key.display()));
        format!("{PROVIDERS_AND_ALERTS}\n[dispute]\nkey_file = \"{}\"\n{prover}", key.display())
    }
}
