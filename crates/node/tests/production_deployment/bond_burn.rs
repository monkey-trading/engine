//! Checks the share of every slashed self-bond that the dispute contracts burn. These tests hold the share to the
//! decided value and to the range the contracts accept. They also check that the runbooks deploy the contracts with
//! the share and read it back.

use std::fs;

use serde::Deserialize;

use super::{MOVE, RUNBOOK, command, inputs};

/// The share of a slashed self-bond that `FaultProof`, `InputProof`, `Availability` and `PriceVote` burn, and the
/// replay dispute game through `Availability`, in basis points.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BondBurn {
    bps: u16,
}

impl BondBurn {
    /// The share, in basis points.
    pub(super) fn bps(&self) -> u16 {
        self.bps
    }
}

#[test]
fn half_of_a_slashed_self_bond_is_burned_within_what_the_contracts_accept() {
    let bps = inputs().bond_burn.bps;
    // Half is an interim value until the watcher calibration study, `research/watcher-calibration/`, sets the share.
    assert_eq!(bps, 5_000);
    // `BondBurn.check` rejects a share outside 1 to 9,999 basis points with `InvalidBondBurn`.
    assert!((1..=9_999).contains(&bps));
}

#[test]
fn the_runbook_deploys_the_fault_proof_with_the_share_and_reads_it_back_from_every_dispute_contract() {
    let bps = inputs().bond_burn.bps;
    let runbook = fs::read_to_string(RUNBOOK).unwrap();
    let line = command(&runbook, "FaultProof.sol:FaultProof");
    let args = format!("--constructor-args $VAULT {bps}");
    assert!(line.ends_with(&args), "the runbook's fault proof deployment lacks `{args}`");
    for contract in ["$FAULT_PROOF", "$INPUT_PROOF", "$AVAILABILITY", "$PRICE_VOTE", "$REPLAY_DISPUTE"] {
        let check = format!("cast call {contract} 'bondBurnBps()(uint16)' --rpc-url $RPC");
        assert!(runbook.contains(&check), "the runbook does not read {contract}'s share back");
    }
    // The launch vault's move deploys these contracts with the deploy runbook's constructor values. Its own check reads
    // the fault proof's and the input proof's shares back, and it checks the others as the deploy runbook does.
    let moving = fs::read_to_string(MOVE).unwrap();
    for contract in ["$FAULT_PROOF", "$INPUT_PROOF"] {
        let check = format!("cast call {contract} 'bondBurnBps()(uint16)' --rpc-url $RPC");
        assert!(moving.contains(&check), "vault-move.md does not read {contract}'s share back");
    }
    assert!(moving.contains(&format!("The last two print `{bps}`")), "vault-move.md does not say what the reads print");
}
