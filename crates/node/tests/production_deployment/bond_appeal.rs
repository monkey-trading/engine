//! The appeal contract's constructor value: the interim appeal period, within what the contract takes, as the runbooks
//! deploy it. The contract takes its vote's terms from the price vote, so the file holds no others.

use std::fs;

use serde::Deserialize;

use super::{DAY, MOVE, RUNBOOK, command, inputs};

/// The contract's own limits (`contracts/src/BondAppeal.sol`): an appeal period from a day to 30 days.
const MIN_APPEAL_PERIOD: u64 = DAY;
const MAX_APPEAL_PERIOD: u64 = 30 * DAY;

/// `BondAppeal`'s appeal period.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BondAppeal {
    appeal_period: u64,
}

#[test]
fn the_appeal_period_is_the_interim_one_and_the_contract_accepts_it() {
    let appeal = inputs().bond_appeal;
    // A member appeals within 7 days of the hold, the interim period.
    assert_eq!(appeal.appeal_period, 7 * DAY);
    assert!((MIN_APPEAL_PERIOD..=MAX_APPEAL_PERIOD).contains(&appeal.appeal_period));
}

#[test]
fn the_runbooks_appeal_deployment_carries_the_input() {
    let appeal = inputs().bond_appeal;
    let args = format!("--constructor-args $VAULT $PRICE_VOTE {}", appeal.appeal_period);
    let runbook = fs::read_to_string(RUNBOOK).unwrap();
    let line = command(&runbook, "BondAppeal.sol:BondAppeal");
    assert!(line.ends_with(&args), "the runbook's appeal deployment lacks `{args}`");
    let moving = fs::read_to_string(MOVE).unwrap();
    assert!(
        moving.contains("(deploy-and-rollback.md#deploy-the-appeal-contract)"),
        "the move does not deploy the appeal contract"
    );
    assert!(
        moving.contains("\"[$FAULT_PROOF,$INPUT_PROOF,$AVAILABILITY,$PRICE_VOTE,$BOND_APPEAL]\""),
        "the launch vault does not name the appeal contract among its dispute contracts"
    );
}
