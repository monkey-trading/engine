//! The replay dispute game's constructor values and the checkpoint store's interval cap: the owner's interim values,
//! within what the contracts take, as the runbooks deploy the game and later name it.

use std::fs;

use alloy::primitives::B256;
use engine_core::machine::TRACE_HORIZON;
use serde::Deserialize;

use super::{DAY, MOVE, RUNBOOK, inputs};

/// The empty engine's state root and the INIT vectors the game's deployment shares with engine-core.
const REPLAY_INIT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../core/tests/fixtures/replay_init.json");
/// `CheckpointStore.MAX_INTERVAL`: five rounds of a 16-way dissection.
pub(super) const MAX_INTERVAL: u64 = 16u64.pow(5);
/// `ReplayDisputeState.MAX_HORIZON_LEVELS`.
const MAX_HORIZON_LEVELS: u8 = 15;
const MINUTE: u64 = 60;
const HOUR: u64 = 3_600;

/// `ReplayDisputeTakeOver`'s, `ReplayDisputeExtension`'s and `ReplayDispute`'s constructor values: the times in
/// seconds, the most a side's list weighs, the rounds of 16 a command's micro-steps take and an empty engine's state
/// root.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReplayDispute {
    move_time: u64,
    proof_window: u64,
    session_time: u64,
    max_list_weight: u64,
    horizon_levels: u8,
    genesis_root: B256,
}

impl ReplayDispute {
    /// The times as the constructors' `uint64[3]` prints them.
    fn times(&self) -> String {
        format!("\"[{},{},{}]\"", self.move_time, self.proof_window, self.session_time)
    }
}

#[derive(Deserialize)]
struct ReplayInit {
    genesis_root: B256,
}

#[test]
fn every_replay_dispute_value_is_the_owners_interim_value() {
    let inputs = inputs();
    let game = inputs.replay_dispute;
    // A 30-minute move, a 6-hour proof window and a 1-hour session (#1698).
    assert_eq!((game.move_time, game.proof_window, game.session_time), (30 * MINUTE, 6 * HOUR, HOUR));
    // The zkVM replay study's N, and a command's micro-steps in eight rounds of 16.
    assert_eq!((game.max_list_weight, game.horizon_levels), (150, 8));
    // A checkpoint covers at most 16^5 commands, five rounds of 16.
    assert_eq!(inputs.vault.max_interval, 1_048_576);
}

#[test]
fn the_game_and_the_store_accept_the_values() {
    let inputs = inputs();
    let game = inputs.replay_dispute;
    // `ReplayDisputeState`'s constructor: each time from a minute to a day, the proof window to 7 days, and a list
    // weight of at least one.
    assert!((MINUTE..=DAY).contains(&game.move_time) && (MINUTE..=DAY).contains(&game.session_time));
    assert!((MINUTE..=7 * DAY).contains(&game.proof_window));
    assert!(game.max_list_weight >= 1);
    // `ReplayDispute`'s: a horizon from one round to `MAX_HORIZON_LEVELS`.
    assert!((1..=MAX_HORIZON_LEVELS).contains(&game.horizon_levels));
    // `CheckpointStore`'s: an interval cap from one command to `MAX_INTERVAL`.
    assert!((1..=MAX_INTERVAL).contains(&inputs.vault.max_interval));
}

#[test]
fn the_horizon_reaches_every_micro_step_of_a_command() {
    let levels = inputs().replay_dispute.horizon_levels;
    assert_eq!(16u64.pow(u32::from(levels)), TRACE_HORIZON, "16^levels micro-steps, engine-core's trace horizon");
}

#[test]
fn the_genesis_root_is_an_empty_engines_state_root() {
    let fixture: ReplayInit = serde_json::from_str(&fs::read_to_string(REPLAY_INIT).unwrap()).unwrap();
    assert_eq!(inputs().replay_dispute.genesis_root, fixture.genesis_root);
}

#[test]
fn the_runbooks_replay_dispute_deployment_carries_the_inputs() {
    let game = inputs().replay_dispute;
    let (root, times, weight, levels) = (game.genesis_root, game.times(), game.max_list_weight, game.horizon_levels);
    let terms = format!("{root} {times} {weight}");
    let take_over = format!("--constructor-args $VAULT $BOND_ESCROW $AVAILABILITY {terms}");
    let extension = format!("--constructor-args $VAULT $BOND_ESCROW $AVAILABILITY $REPLAY_TAKE_OVER {terms}");
    let dispute = format!("--constructor-args $VAULT $BOND_ESCROW $AVAILABILITY $REPLAY_EXTENSION {terms} {levels}");
    let runbook = fs::read_to_string(RUNBOOK).unwrap();
    for (contract, args) in [
        ("ReplayDisputeTakeOver.sol:ReplayDisputeTakeOver", take_over),
        ("ReplayDisputeExtension.sol:ReplayDisputeExtension", extension),
        ("ReplayDispute.sol:ReplayDispute", dispute),
    ] {
        let line = runbook.lines().find(|line| line.contains(contract)).expect("the runbook deploys the game");
        assert!(line.trim().ends_with(&args), "the runbook's {contract} deployment lacks `{args}`");
    }
    let moving = fs::read_to_string(MOVE).unwrap();
    assert!(
        moving.contains("(deploy-and-rollback.md#deploy-the-replay-dispute-game)"),
        "the move does not deploy the game"
    );
}

/// The game is deployed unnamed, and one timelock batch later names it among the vault's dispute contracts and sets the
/// step verifier and the release program record, so the vault never names a game whose proofs cannot be checked.
#[test]
fn the_runbooks_name_the_game_its_verifier_and_its_program_record_in_one_batch() {
    let runbook = fs::read_to_string(RUNBOOK).unwrap();
    let name = "$(cast calldata 'addDisputeContract(address)' $REPLAY_DISPUTE)";
    let verifier = "$(cast calldata 'setVerifier(address)' $STEP_VERIFIER)";
    let programs = "$(cast calldata 'setPrograms(address)' $PROGRAMS)";
    assert!(
        runbook.lines().any(|line| line.trim() == format!("PAYLOADS=\"[{name},{verifier},{programs}]\"")),
        "no batch of the runbook names the game, its verifier and its program record"
    );
    assert!(
        runbook.lines().any(|line| line.trim() == "TARGETS=\"[$STORE,$PROOFS,$PROOFS]\""),
        "the batch is not to the checkpoint store and twice to the game's proofs contract"
    );
    let moving = fs::read_to_string(MOVE).unwrap();
    assert!(
        moving.contains("(deploy-and-rollback.md#name-the-replay-dispute-game)"),
        "the move does not say how the game is named"
    );
}
