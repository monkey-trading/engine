// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ARB_SYS, ArbSys} from "./ArbSys.sol";

/// @title InputRecords
/// @notice The count, running hash and emission times of the events the engine mirrors from a contract, so a
/// checkpoint's claim about which of them its state consumed can be checked against the contract's own storage.
/// @notice The encoding, which the engine shares (`engine_core::inputs`, and the vectors in
/// `crates/core/tests/fixtures/input_records.json`): the n-th mirrored event's record is its kind, the
/// event's topic0, then the block number and the timestamp of its emission as 32-byte big-endian words,
/// then `abi.encode` of the event's fields, indexed ones included, in their declared order. The hash
/// before any event is zero, and after the n-th it is `keccak256(hash_{n-1} ‖ keccak256(record_n))`.
/// @notice The block number is the one the chain's logs carry: Arbitrum's L2 block number from `ArbSys`, or
/// `block.number` on a chain where `ArbSys` does not answer.
/// @dev Not upgradeable; a contract inherits it and records each mirrored event as it emits it.
abstract contract InputRecords {
    /// @notice The hash after one mirrored event and the time of the block that emitted it.
    struct Input {
        bytes32 hash;
        uint64 time;
    }

    Input[] private inputs;

    /// @notice No `n`-th mirrored event has been emitted.
    error NoInput(uint256 n);

    /// @notice How many mirrored events this contract has emitted.
    function inputCount() external view returns (uint256) {
        return inputs.length;
    }

    /// @notice The running hash after the `n`-th mirrored event, zero for `n` zero. Reverts past the count.
    function inputHashAt(uint256 n) external view returns (bytes32) {
        if (n == 0) return 0;
        if (n > inputs.length) revert NoInput(n);
        return inputs[n - 1].hash;
    }

    /// @notice The timestamp of the block that emitted the `n`-th mirrored event, counted from one.
    function inputTimeAt(uint256 n) external view returns (uint64) {
        if (n == 0 || n > inputs.length) revert NoInput(n);
        return inputs[n - 1].time;
    }

    /// @dev Records a mirrored event of `kind`, its topic0, whose fields `abi.encode` to `fields`.
    function _recordInput(bytes32 kind, bytes memory fields) internal {
        uint256 count = inputs.length;
        bytes32 previous = count == 0 ? bytes32(0) : inputs[count - 1].hash;
        bytes32 record = keccak256(abi.encodePacked(kind, _blockNumber(), block.timestamp, fields));
        inputs.push(Input(keccak256(abi.encodePacked(previous, record)), uint64(block.timestamp)));
    }

    /// @dev The number of the block this call runs in, as the chain's logs carry it: `ArbSys.arbBlockNumber` on
    /// Arbitrum, where `block.number` is an estimate of Ethereum's, else `block.number`. A precompile that does not
    /// answer with one word, as on a chain without it, falls back.
    function _blockNumber() internal view returns (uint256) {
        (bool ok, bytes memory answer) = address(ARB_SYS).staticcall(abi.encodeCall(ArbSys.arbBlockNumber, ()));
        return ok && answer.length == 32 ? abi.decode(answer, (uint256)) : block.number;
    }
}
