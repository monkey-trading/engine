//! INIT's continuation hash and an empty engine's state root, against the vectors `contracts/src/ReplayInit.sol` and
//! the replay dispute game's deployment share (`tests/fixtures/replay_init.json`).

use alloy_primitives::B256;
use engine_core::Engine;
use engine_core::machine::{Continuation, InputCommitment};
use serde::Deserialize;

#[derive(Deserialize)]
struct Fixture {
    genesis_root: B256,
    vectors: Vec<Vector>,
}

#[derive(Deserialize)]
struct Vector {
    seq: u64,
    ts: i64,
    root: B256,
    len: u64,
    seal: B256,
    hash: B256,
}

#[test]
fn init_hashes_and_the_genesis_root_are_the_vectors_the_game_holds() {
    let fixture: Fixture =
        serde_json::from_str(include_str!("../fixtures/replay_init.json")).expect("the vectors parse");
    assert_eq!(B256::from(Engine::new().state_root()), fixture.genesis_root, "an empty engine's root");
    assert!(fixture.vectors.len() >= 4);
    for vector in &fixture.vectors {
        let input = InputCommitment { root: vector.root, len: vector.len, seal: Some(vector.seal) };
        let init = Continuation::init(vector.seq, vector.ts, input, true);
        assert_eq!(init.hash(), vector.hash, "INIT at seq {}", vector.seq);
    }
}
