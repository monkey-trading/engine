//! `InputProof`'s constructor value: the interim allowed lag, within what the contract takes, as the runbooks deploy
//! and check it.

use std::fs;

use serde::Deserialize;

use super::{DAY, MOVE, RUNBOOK, inputs};

/// The seconds before a checkpoint's stamp by which it must count every event a mirrored contract emitted.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InputProof {
    allowed_lag: u64,
}

#[test]
fn the_allowed_lag_is_the_interim_value_the_input_proof_takes() {
    let lag = inputs().input_proof.allowed_lag;
    // Twelve hours until the watcher calibration (#1683) sets it.
    assert_eq!(lag, DAY / 2);
    // The constructor's `InvalidAllowedLag`: an hour to seven days.
    assert!((3_600..=7 * DAY).contains(&lag));
}

#[test]
fn the_runbooks_deploy_and_check_the_input_proof_with_the_allowed_lag() {
    let lag = inputs().input_proof.allowed_lag;
    let runbook = fs::read_to_string(RUNBOOK).unwrap();
    let line = runbook
        .lines()
        .find(|line| line.contains("InputProof.sol:InputProof"))
        .expect("the runbook deploys the input proof");
    let args = format!("--constructor-args $VAULT {lag}");
    assert!(line.trim().ends_with(&args), "the runbook's input proof deployment lacks `{args}`");
    // Each vault names it among its dispute contracts between the fault proof and the availability contract, the
    // launch vault's with the price vote after them, and each check reads the lag back.
    let moving = fs::read_to_string(MOVE).unwrap();
    let pages = [
        ("deploy-and-rollback.md", &runbook, "\"[$FAULT_PROOF,$INPUT_PROOF,$AVAILABILITY]\""),
        ("vault-move.md", &moving, "\"[$FAULT_PROOF,$INPUT_PROOF,$AVAILABILITY,$PRICE_VOTE]\""),
    ];
    for (page, text, disputes) in pages {
        assert!(text.contains(disputes), "{page}'s vault does not name exactly {disputes}");
        assert!(text.contains("'allowedLag()(uint64)'"), "{page} does not read the allowed lag back");
        assert!(text.contains(&format!("`{lag}`")), "{page} does not say what the lag check prints");
    }
}
