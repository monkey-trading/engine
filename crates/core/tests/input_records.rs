//! The records and running hashes of the events the engine mirrors, against the vectors the contracts' tests share
//! (`tests/fixtures/input_records.json`, computed with `cast` apart from either side).

use alloy_primitives::{B256, keccak256};
use engine_core::inputs::InputRecord;
use serde::Deserialize;

#[derive(Deserialize)]
struct Fixture {
    chains: Vec<Chain>,
}

#[derive(Deserialize)]
struct Chain {
    contract: String,
    records: Vec<Vector>,
}

#[derive(Deserialize)]
struct Vector {
    event: String,
    kind: B256,
    block: u64,
    time: u64,
    fields: alloy_primitives::Bytes,
    record: alloy_primitives::Bytes,
    record_hash: B256,
    hash: B256,
}

#[test]
fn every_vector_chains_as_the_definition_says() {
    let fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/input_records.json")).expect("the vectors parse");
    assert_eq!(fixture.chains.iter().map(|chain| chain.contract.as_str()).collect::<Vec<_>>(), ["staking", "registry"]);
    for chain in &fixture.chains {
        assert!(chain.records.len() >= 4, "{} has too few vectors", chain.contract);
        let mut hash = B256::ZERO;
        for (n, vector) in chain.records.iter().enumerate() {
            let at = format!("{} record {}", chain.contract, n + 1);
            assert_eq!(vector.kind, keccak256(vector.event.as_bytes()), "{at}: kind");
            let record =
                InputRecord { kind: vector.kind, block: vector.block, time: vector.time, fields: &vector.fields };
            assert_eq!(record.encode(), vector.record.to_vec(), "{at}: record");
            assert_eq!(keccak256(record.encode()), vector.record_hash, "{at}: record hash");
            hash = record.chain(hash);
            assert_eq!(hash, vector.hash, "{at}: running hash");
        }
    }
}
