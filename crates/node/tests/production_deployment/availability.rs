//! The availability contract's constructor values: the interim deadline and gas rate, within what the contract takes,
//! as the runbooks deploy them.

use std::fs;

use serde::Deserialize;

use super::{DAY, MOVE, RUNBOOK, USDC, inputs};

/// `Availability`'s deadline, in seconds from a challenge's opening, and the USDC base units a lost bond pays its
/// publisher per byte of calldata.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Availability {
    deadline: u64,
    gas_rate: u64,
}

#[test]
fn the_availability_values_are_the_interim_ones() {
    let availability = inputs().availability;
    // A 2-hour deadline (#1675) and a gas rate of 64 base units a byte, about 100 times the measured cost of a range,
    // until the watcher calibration (#1683) sizes them.
    assert_eq!(availability.deadline, 2 * 3_600);
    assert_eq!(availability.gas_rate, 64);
    // A 1 MB range took 1.1 MB of calldata and cost $0.60 at the measured prices: the rate pays about $67 a MiB.
    assert_eq!(availability.gas_rate * (1 << 20) / USDC, 67);
}

#[test]
fn the_availability_contract_accepts_its_values_and_its_gas_pay_stays_inside_the_bond() {
    let inputs = inputs();
    let (availability, bond) = (inputs.availability, inputs.bond_escrow.availability_bond());
    // The constructor takes a deadline from a minute to 7 days.
    assert!((60..=7 * DAY).contains(&availability.deadline));
    // A range of a point's 1 MiB with one more entry, the largest instruction with small events, pays its publisher
    // less than the base bond. Nothing bounds an instruction's events, so a larger range can pay more, which the
    // contract caps at the forfeit.
    let largest = (1u64 << 20) + engine_core::bounds::MAX_COMMAND_BYTES as u64;
    assert!(availability.gas_rate * largest < bond);
}

#[test]
fn the_runbooks_availability_deployment_carries_the_inputs() {
    let Availability { deadline, gas_rate } = inputs().availability;
    let args = format!("--constructor-args $VAULT $BOND_ESCROW {deadline} {gas_rate}");
    let runbook = fs::read_to_string(RUNBOOK).unwrap();
    let line = runbook
        .lines()
        .find(|line| line.contains("Availability.sol:Availability"))
        .expect("the runbook deploys the availability contract");
    assert!(line.trim().ends_with(&args), "the runbook's availability deployment lacks `{args}`");
    assert!(
        runbook
            .lines()
            .any(|line| line.contains("CheckpointHolds.sol:CheckpointHolds") && line.trim().ends_with("$VAULT")),
        "the runbook deploys the holds over the vault"
    );
    let moving = fs::read_to_string(MOVE).unwrap();
    assert!(
        moving.contains("(deploy-and-rollback.md#deploy-the-holds-and-availability-challenges)"),
        "the move does not deploy the availability contract"
    );
}
