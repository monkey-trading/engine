//! The guest's statement against the vector the contracts' tests share (`contracts/test/fixtures/step-statement.json`):
//! every field of `StepStatement` holds a value of its own, and its 18-word ABI encoding is written out apart from
//! either side, so a field added or reordered on one side fails here or in the contracts' test.

use alloy_primitives::{Address, B256};
use engine_core::guest::{Binding, Statement};
use engine_core::machine::{Claim, InputCommitment};
use serde_json::Value;

const VECTOR: &str = include_str!("../../../contracts/test/fixtures/step-statement.json");

fn hash(vector: &Value, field: &str) -> B256 {
    vector[field].as_str().unwrap_or_else(|| panic!("{field}")).parse().expect("32 bytes of hex")
}

fn number(vector: &Value, field: &str) -> u64 {
    vector[field].as_u64().unwrap_or_else(|| panic!("{field}"))
}

#[test]
fn the_guests_statement_encodes_to_the_vector_and_decodes_from_it() {
    let vector: Value = serde_json::from_str(VECTOR).expect("the vector parses");
    let address = |field: &str| -> Address { vector[field].as_str().expect(field).parse().expect("20 bytes of hex") };
    let statement = Statement {
        binding: Binding {
            chain_id: number(&vector, "chainId"),
            vault: address("vault"),
            game: address("game"),
            release: hash(&vector, "release"),
            step: number(&vector, "step"),
        },
        input: InputCommitment {
            root: hash(&vector, "inputRoot"),
            len: number(&vector, "inputLength"),
            seal: Some(hash(&vector, "inputSeal")),
        },
        pre: Claim { root: hash(&vector, "preRoot"), continuation: hash(&vector, "preContinuation") },
        post: Claim { root: hash(&vector, "postRoot"), continuation: hash(&vector, "postContinuation") },
        halt: Some(hash(&vector, "postHalt")),
        lists: [hash(&vector, "firstList"), hash(&vector, "secondList")],
        weights: [number(&vector, "firstWeight"), number(&vector, "secondWeight")],
        malformed: vector["malformed"].as_bool().expect("malformed"),
    };
    let encoded: Vec<u8> = hex::decode(vector["encoded"].as_str().expect("encoded").trim_start_matches("0x")).unwrap();
    assert_eq!(encoded.len(), 18 * 32);
    assert_eq!(statement.encode(), encoded, "the guest's encoding is the vector's");
    assert_eq!(Statement::decode(&encoded), Ok(statement), "and decodes back to every field");
}
