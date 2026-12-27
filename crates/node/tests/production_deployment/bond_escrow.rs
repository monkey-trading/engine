//! The bond escrow's constructor values: the owner's interim bonds, within what the contract takes, as the runbooks
//! deploy them.

use std::fs;

use serde::Deserialize;

use super::{BPS, DAY, MOVE, RUNBOOK, USDC, inputs};

/// `BondEscrow`'s base bonds, in USDC base units, the share of an inconclusive challenge's bond it forfeits, in basis
/// points, the most its multiplier reaches, and the seconds after which the multiplier halves.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BondEscrow {
    availability_bond: u64,
    price_bond: u64,
    replay_bond: u64,
    inconclusive_forfeit_bps: u64,
    max_multiple: u64,
    halving_period: u64,
}

impl BondEscrow {
    /// The availability challenge's base bond, in USDC base units.
    pub(super) fn availability_bond(&self) -> u64 {
        self.availability_bond
    }
}

#[test]
fn every_bond_escrow_value_is_1675s_interim_value() {
    let escrow = inputs().bond_escrow;
    // Availability $5,000, price and replay $25,000 and an inconclusive challenge forfeiting 20% of its bond (#1675),
    // and each bond reaching at most eight times its base and halving back after 30 days (#1689, owner 2026-12-17),
    // until the watcher calibration (#1683) sizes them.
    let bonds = (escrow.availability_bond, escrow.price_bond, escrow.replay_bond);
    assert_eq!(bonds, (5_000 * USDC, 25_000 * USDC, 25_000 * USDC));
    assert_eq!(escrow.inconclusive_forfeit_bps, 2_000);
    assert_eq!((escrow.max_multiple, escrow.halving_period), (8, 30 * DAY));
}

#[test]
fn the_bond_escrow_accepts_its_values() {
    let escrow = inputs().bond_escrow;
    // The constructor: a cap that is a power of two from 2 to 2^64 (every u64 power of two from 2 is), nonzero bonds
    // whose largest multiple fits (a u64 times a u64 always does), a share from 1 to 10,000 basis points and a nonzero
    // halving period.
    assert!(escrow.max_multiple >= 2 && escrow.max_multiple.is_power_of_two());
    assert!([escrow.availability_bond, escrow.price_bond, escrow.replay_bond].iter().all(|&bond| bond > 0));
    assert!((1..=BPS).contains(&escrow.inconclusive_forfeit_bps));
    assert!(escrow.halving_period > 0);
}

#[test]
fn the_runbooks_bond_escrow_deployment_carries_the_inputs() {
    let BondEscrow { availability_bond, price_bond, replay_bond, .. } = inputs().bond_escrow;
    let BondEscrow { inconclusive_forfeit_bps: bps, max_multiple, halving_period, .. } = inputs().bond_escrow;
    let args = format!(
        "--constructor-args $USDC $VAULT {availability_bond} {price_bond} {replay_bond} {bps} {max_multiple} \
         {halving_period}"
    );
    let runbook = fs::read_to_string(RUNBOOK).unwrap();
    let line = runbook
        .lines()
        .find(|line| line.contains("BondEscrow.sol:BondEscrow"))
        .expect("the runbook deploys the bond escrow");
    assert!(line.trim().ends_with(&args), "the runbook's bond escrow deployment lacks `{args}`");
    let moving = fs::read_to_string(MOVE).unwrap();
    assert!(moving.contains("(deploy-and-rollback.md#deploy-the-bond-escrow)"), "the move does not deploy the escrow");
}
