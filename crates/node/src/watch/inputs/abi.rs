//! `InputProof`'s ABI (`contracts/src/InputProof.sol`), with the reads of the sources it resolves and the vault's own
//! check that names it, as `contracts/src/` declares them.

use alloy::sol;

sol! {
    struct InputCounter { uint64 count; bytes32 hash; }
    function proveMismatch(uint64 seq, uint64 epoch, InputCounter[6] counters, uint8 source, address recipient)
        external
        returns (uint64 struckEpoch, address member, uint256 taken);
    function proveBelow(
        uint64 seq,
        uint64 epoch,
        InputCounter[6] counters,
        uint64 earlier,
        InputCounter[6] earlierCounters,
        uint8 source,
        address recipient
    ) external returns (uint64 struckEpoch, address member, uint256 taken);
    function proveStale(
        uint64 seq, uint64 epoch, InputCounter[6] counters, uint8 source, uint64 index, address recipient
    ) external returns (uint64 struckEpoch, address member, uint256 taken);
    function mismatchCommitment(
        uint64 seq, uint64 epoch, InputCounter[6] counters, uint8 source, address recipient
    ) external view returns (bytes32);
    function belowCommitment(
        uint64 seq,
        uint64 epoch,
        InputCounter[6] counters,
        uint64 earlier,
        InputCounter[6] earlierCounters,
        uint8 source,
        address recipient
    ) external view returns (bytes32);
    function staleCommitment(
        uint64 seq, uint64 epoch, InputCounter[6] counters, uint8 source, uint64 index, address recipient
    ) external view returns (bytes32);
    function keep(uint64[] seqs) external;
    function struck(uint64 seq, uint64 epoch, bytes32 inputs)
        external
        view
        returns (uint64 turn, uint16 position, uint64 stamp);
    function sourceOf(uint8 source) external view returns (address);
    function allowedLag() external view returns (uint64);
    function vault() external view returns (address);
    function isDisputeContract(address account) external view returns (bool);
    function epochStruck(uint64 epoch) external view returns (bool);
    function inputCount() external view returns (uint256);
    function inputHashAt(uint256 n) external view returns (bytes32);
    function inputTimeAt(uint256 n) external view returns (uint64);
    event InputsProven(
        uint64 indexed epoch,
        uint64 indexed seq,
        address indexed prover,
        uint8 kind,
        uint8 source,
        address member,
        address recipient,
        uint256 taken
    );
    error UnknownCheckpoint(uint64 seq, uint64 epoch);
    error CountersMismatch(uint64 seq);
    error InvalidSource(uint8 source);
    error NotProvable(uint8 source);
    error NoMismatch(uint8 source);
    error NotEarlier(uint64 earlier, uint64 seq);
    error DifferentAssignment(uint64 earlier, uint64 seq);
    error NotBelow(uint8 source);
    error NotStale(uint8 source, uint64 index);
}

/// What a revert's data names: the `InputProof` error whose selector it starts with, by its signature, or as the fault
/// proof's reasons name it.
pub(crate) fn revert_reason(data: &[u8]) -> String {
    use alloy::sol_types::SolError;
    let known = [
        (UnknownCheckpoint::SELECTOR, UnknownCheckpoint::SIGNATURE),
        (CountersMismatch::SELECTOR, CountersMismatch::SIGNATURE),
        (InvalidSource::SELECTOR, InvalidSource::SIGNATURE),
        (NotProvable::SELECTOR, NotProvable::SIGNATURE),
        (NoMismatch::SELECTOR, NoMismatch::SIGNATURE),
        (NotEarlier::SELECTOR, NotEarlier::SIGNATURE),
        (DifferentAssignment::SELECTOR, DifferentAssignment::SIGNATURE),
        (NotBelow::SELECTOR, NotBelow::SIGNATURE),
        (NotStale::SELECTOR, NotStale::SIGNATURE),
    ];
    match known.iter().find(|(selector, _)| data.starts_with(selector)) {
        Some((_, signature)) => (*signature).to_owned(),
        None => crate::watch::prove::artefact::revert_reason(data),
    }
}
