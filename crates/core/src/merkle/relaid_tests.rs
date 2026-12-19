//! Each change to a collection in leaves of its own from `V114` keeps the root a tree built afresh from the state
//! takes, at the sites the engine's own scenarios reach only before `V114`: a fault's haircut and withheld share, and
//! the time in office a staking epoch's close carries and starts.

use std::collections::BTreeMap;

use crate::Fixed;
use crate::emissions::TokenUnits;
use crate::engine::Engine;
use crate::operator_faults::{FaultProofConfig, Penalty};
use crate::protocol::ProtocolVersion;
use crate::staking::{Staking, StakingConfig, Stint, TimeInOffice, UsdcUnits};
use crate::types::{AccountId, Millis};

const DAY_MS: Millis = 86_400_000;
const FIRST: AccountId = AccountId([0xa1; 20]);
const SECOND: AccountId = AccountId([0xa2; 20]);

/// An engine at `V114` with the fault proof contract recorded and staking counting time in office: two members
/// served in the open epoch, a stint past its end, and the first member's haircut and withheld share.
fn penalised() -> Engine {
    let mut engine = Engine::new();
    engine.protocol_version = ProtocolVersion::V114;
    // A root follows a command.
    engine.last_seq = Some(1);
    let penalty = Penalty { initial_bps: 5_000, decay_ms: 10 * DAY_MS };
    engine.operator_faults.config = Some(FaultProofConfig { contract: AccountId([0xfa; 20]), penalty });
    engine.operator_faults.haircuts.insert(FIRST, 0);
    engine.operator_faults.withheld.insert(FIRST, 7);
    let config = StakingConfig { liquidity_floor: Fixed::ONE, epoch_ms: DAY_MS, start_ms: 0, cooldown_ms: DAY_MS };
    let stint = Stint { account: SECOND, from: DAY_MS, to: DAY_MS + 3_600_000, haircut: None };
    let office = TimeInOffice {
        since: 0,
        served: BTreeMap::from([(FIRST, 1_000), (SECOND, 2_000)]),
        later: vec![stint],
        inherited_to: None,
    };
    engine.staking = Some(Staking {
        config,
        epoch: 0,
        distributed: UsdcUnits(0),
        mirrored_through: None,
        completed_through: None,
        office: Some(office),
        staked_total: Some(TokenUnits(0)),
        carried_through: None,
        remirror: None,
    });
    engine
}

/// Checks the root `engine` keeps up is the root of a tree built afresh from its state.
fn assert_fresh(engine: &mut Engine, at: &str) {
    let kept = engine.state_root();
    let encoded = serde_json::to_string(engine).expect("the engine encodes");
    let mut fresh: Engine = serde_json::from_str(&encoded).expect("and decodes");
    assert_eq!(fresh.state_root(), kept, "{at}");
}

#[test]
fn a_close_carrying_time_in_office_and_dropping_a_spent_haircut_keeps_a_fresh_trees_root() {
    let mut engine = penalised();
    assert_fresh(&mut engine, "before");
    // The epoch closes a day and a half on: the stint past its end carries into the next epoch's time in office.
    engine.now = DAY_MS + DAY_MS / 2;
    engine.carry_time_in_office(DAY_MS);
    assert_fresh(&mut engine, "the close carries the time in office");
    // Eleven days on the haircut is spent, and a count started afresh drops it and every share withheld.
    engine.now = 11 * DAY_MS;
    engine.start_time_in_office();
    assert!(engine.operator_faults.haircuts.is_empty() && engine.operator_faults.withheld.is_empty());
    assert_fresh(&mut engine, "the count starts afresh");
}
