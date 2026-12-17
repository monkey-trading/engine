//! The `engine` binary's argument parsing, tested apart from `main.rs`, which declares this module.

use super::*;

#[test]
fn custody_audit_requires_independent_signer_and_owns_the_domain() {
    assert!(Cli::try_parse_from(["engine", "replay", "--log", "public", "--custody-config", "audit.toml"]).is_err());
    let signer = "0x1111111111111111111111111111111111111111";
    assert!(
        Cli::try_parse_from([
            "engine",
            "replay",
            "--log",
            "public",
            "--custody-config",
            "audit.toml",
            "--signer",
            signer
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "engine",
            "replay",
            "--log",
            "public",
            "--custody-config",
            "audit.toml",
            "--signer",
            signer,
            "--chain-id",
            "31337",
            "--vault",
            signer
        ])
        .is_err()
    );
}

#[test]
fn strict_replay_without_custody_config_keeps_existing_arguments() {
    let cli = Cli::try_parse_from(["engine", "replay", "--log", "public"]).unwrap();
    assert!(matches!(cli.cmd, Cmd::Replay { custody_config: None, signer: None, .. }));
    let signer = "0x1111111111111111111111111111111111111111";
    let cli = Cli::try_parse_from([
        "engine",
        "replay",
        "--log",
        "public",
        "--chain-id",
        "31337",
        "--vault",
        signer,
        "--signer",
        signer,
    ])
    .unwrap();
    assert!(matches!(cli.cmd, Cmd::Replay { custody_config: None, chain_id: Some(31337), signer: Some(_), .. }));
}

#[test]
fn exit_proof_takes_an_account_the_house_or_a_deposit_id_but_only_one() {
    let account = "0x1111111111111111111111111111111111111111";
    let base = ["engine", "exit-proof", "--log", "public", "--seq", "7"];
    assert!(Cli::try_parse_from(base).is_err(), "a subject is required");
    let cli = Cli::try_parse_from([&base[..], &["--account", account]].concat()).unwrap();
    assert!(matches!(cli.cmd, Cmd::ExitProof { seq: 7, account: Some(_), house: false, deposit: None, .. }));
    assert!(Cli::try_parse_from([&base[..], &["--house"]].concat()).is_ok());
    let cli = Cli::try_parse_from([&base[..], &["--deposit", "3"]].concat()).unwrap();
    assert!(matches!(cli.cmd, Cmd::ExitProof { account: None, house: false, deposit: Some(3), .. }));
    assert!(Cli::try_parse_from([&base[..], &["--house", "--account", account]].concat()).is_err());
    assert!(Cli::try_parse_from([&base[..], &["--deposit", "3", "--account", account]].concat()).is_err());
    assert!(Cli::try_parse_from([&base[..], &["--deposit", "3", "--house"]].concat()).is_err());
}

#[test]
fn ct_watch_needs_a_config_and_takes_allow_mock_as_a_flag() {
    assert!(Cli::try_parse_from(["engine", "ct-watch"]).is_err());
    let cli = Cli::try_parse_from(["engine", "ct-watch", "--config", "watch.toml"]).unwrap();
    assert!(matches!(cli.cmd, Cmd::CtWatch(_)));
    assert!(Cli::try_parse_from(["engine", "ct-watch", "-c", "watch.toml", "--allow-mock"]).is_ok());
}

#[test]
fn replay_checks_run_ends_unless_every_seal_is_asked_for_with_its_workers() {
    let cli = Cli::try_parse_from(["engine", "replay", "--log", "public"]).unwrap();
    assert!(matches!(cli.cmd, Cmd::Replay { every_seal: false, replay_workers: None, .. }));
    let cli =
        Cli::try_parse_from(["engine", "replay", "--log", "public", "--every-seal", "--replay-workers", "3"]).unwrap();
    assert!(matches!(cli.cmd, Cmd::Replay { every_seal: true, replay_workers: Some(n), .. } if n.get() == 3));
    // Workers check every seal ahead, so they come only with `--every-seal`.
    assert!(Cli::try_parse_from(["engine", "replay", "--log", "public", "--replay-workers", "3"]).is_err());
}

#[test]
fn replay_in_ranges_takes_a_snapshot_directory_its_jobs_and_every_seal() {
    let cli =
        Cli::try_parse_from(["engine", "replay", "--log", "public", "--snapshots", "daily", "--jobs", "6"]).unwrap();
    assert!(
        matches!(cli.cmd, Cmd::Replay { snapshots: Some(_), jobs: Some(n), every_seal: false, .. } if n.get() == 6)
    );
    // Jobs are ranges at once, so they come only with snapshots.
    assert!(Cli::try_parse_from(["engine", "replay", "--log", "public", "--jobs", "6"]).is_err());
    // Each range checks every seal with `--every-seal`, on its workers.
    let every =
        ["engine", "replay", "--log", "public", "--snapshots", "daily", "--every-seal", "--replay-workers", "3"];
    let cli = Cli::try_parse_from(every).unwrap();
    assert!(
        matches!(cli.cmd, Cmd::Replay { snapshots: Some(_), every_seal: true, replay_workers: Some(n), .. } if n.get() == 3)
    );
}

/// `--log` and `--carry-source` take an archive's URL as well as a path, in `engine replay`, `engine exit-proof` and
/// `engine carry`, and refuse a URL that names a query.
#[test]
fn a_published_log_is_a_path_or_an_archives_url() {
    let url = "https://node.example";
    let cli = Cli::try_parse_from(["engine", "replay", "--log", url, "--carry-source", "source"]).unwrap();
    let Cmd::Replay { log, carry_source, .. } = cli.cmd else { panic!("a replay") };
    assert_eq!(log, PublishedLog::Url(url.parse().unwrap()));
    assert_eq!(carry_source, Some(PublishedLog::Path("source".into())));
    let exit =
        Cli::try_parse_from(["engine", "exit-proof", "--log", "http://127.0.0.1:8080/", "--seq", "7", "--house"]);
    assert!(matches!(exit.unwrap().cmd, Cmd::ExitProof { log: PublishedLog::Url(_), .. }));
    assert!(Cli::try_parse_from(["engine", "carry", "--log", url, "--check"]).is_ok());
    assert!(Cli::try_parse_from(["engine", "replay", "--log", "https://node.example/?page=2"]).is_err());
}

/// A log's URL in an archive's bucket is read through the vault's checkpoint: `engine replay` takes `--seq` and
/// `--state-root` together, and `engine exit-proof` takes `--state-root` beside its `--seq`.
#[test]
fn a_buckets_log_is_read_through_the_seq_and_state_root_the_vault_holds() {
    let (url, root) = (
        "https://archive.example/log/42161/0x0000000000000000000000000000000000000001/",
        "0x".to_owned() + &"ab".repeat(32),
    );
    let cli = Cli::try_parse_from(["engine", "replay", "--log", url, "--seq", "7", "--state-root", &root]).unwrap();
    let Cmd::Replay { log, seq, state_root, .. } = cli.cmd else { panic!("a replay") };
    assert!(matches!(log, PublishedLog::Bucket(_)));
    assert_eq!((seq, state_root), (Some(7), Some(root.parse().unwrap())));
    assert!(Cli::try_parse_from(["engine", "replay", "--log", url, "--seq", "7"]).is_err(), "a seq needs its root");
    assert!(Cli::try_parse_from(["engine", "replay", "--log", url, "--state-root", &root]).is_err(), "a root its seq");
    let exit = ["engine", "exit-proof", "--log", url, "--seq", "7", "--state-root", &root, "--house"];
    assert!(matches!(Cli::try_parse_from(exit).unwrap().cmd, Cmd::ExitProof { state_root: Some(_), .. }));
}
