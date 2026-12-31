//! The fake contract's empty values: a record the vault does not hold, and a challenge with nothing set.

use super::*;

/// A record the vault does not hold.
pub(super) fn record() -> StoredCheckpoint {
    StoredCheckpoint {
        root: B256::ZERO,
        prefix: B256::ZERO,
        inputs: B256::ZERO,
        sealLink: B256::ZERO,
        points: B256::ZERO,
        release: B256::ZERO,
        signer: Address::ZERO,
        epoch: 0,
        position: 0,
        stamp: 0,
        turn: 0,
        generation: 0,
        postedAt: 0,
    }
}

/// A challenge of checkpoint `seq` with nothing else set.
pub(super) fn challenge_of(seq: u64) -> Challenge {
    Challenge {
        challenger: Address::ZERO,
        seq,
        index: 0,
        dueAt: 0,
        postedAt: 0,
        epoch: 1,
        position: 0,
        status: 0,
        bounded: false,
        command: false,
        turn: 0,
        firstSeq: 0,
        endSeq: 0,
        bond: U256::from(1),
        points: FixedBytes::ZERO,
        startPrefix: FixedBytes::ZERO,
        endPrefix: FixedBytes::ZERO,
    }
}
