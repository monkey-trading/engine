//! The records of the events the engine mirrors from a contract that counts and hashes them, `Staking` and the
//! operator registry (`contracts/src/InputRecords.sol`, which holds the definition): the n-th mirrored event's record
//! is its kind, the event's topic0, then the block number and the timestamp of its emission as 32-byte big-endian
//! words, then `abi.encode` of the event's fields, indexed ones included, in their declared order. The contract's
//! running hash is zero before any event and `keccak256(hash_{n-1} ‖ keccak256(record_n))` after the n-th. The
//! vectors in `tests/fixtures/input_records.json`, which the contracts' tests share, hold both sides to it.

use alloy_primitives::{B256, U256, keccak256};

/// One mirrored event as its contract records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputRecord<'a> {
    /// The event's topic0, `keccak256` of its signature.
    pub kind: B256,
    /// The number of the block that emitted it, as the chain's logs carry it.
    pub block: u64,
    /// The timestamp, in seconds, of the block that emitted it.
    pub time: u64,
    /// `abi.encode` of the event's fields, indexed ones included, in their declared order.
    pub fields: &'a [u8],
}

impl InputRecord<'_> {
    /// The record's bytes: the kind, the block and the time as words, then the fields.
    pub fn encode(&self) -> Vec<u8> {
        [self.kind.as_slice(), &U256::from(self.block).to_be_bytes::<32>(), &U256::from(self.time).to_be_bytes::<32>()]
            .concat()
            .into_iter()
            .chain(self.fields.iter().copied())
            .collect()
    }

    /// The contract's running hash after this record, from `previous`, its hash before it.
    pub fn chain(&self, previous: B256) -> B256 {
        keccak256([previous.as_slice(), keccak256(self.encode()).as_slice()].concat())
    }
}
