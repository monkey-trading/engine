// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Strings} from "@openzeppelin-contracts/utils/Strings.sol";

/// @title ReplayInit
/// @notice Hashes INIT(seq, stamp, I), the continuation a disputed command's micro-steps start from: the keccak hash of
/// the canonical JSON `engine-core` encodes `Continuation::init(seq, ts, I, true)` as, a command whose seal is in the v2
/// format, which hashes its log entry in 64 KiB chunks. Every field past I is the same for every command: no input
/// chunk read yet, the entry digest begun with `engine.log.command.v2`, no event, and the program at its input phase.
/// @dev `ReplayDispute` deploys it; it holds no state. The encoding is held to `engine-core`'s by the vectors in
/// `crates/core/tests/fixtures/replay_init.json`.
contract ReplayInit {
    /// @dev The SHA-256 state after `engine.log.command.v2`, as the entry digest serializes it: the eight initial words
    /// little-endian, the block count, the 21 bytes and their length, zero-padded.
    bytes private constant TAIL = bytes.concat(
        '},"digest":{"chunked":true,"len":0,"in_chunk":0,"midstate":"0x67e6096a85ae67bb72f36e3c3af54fa57f520e',
        "518c68059babd9831f19cde05b000000000000000015656e67696e652e6c6f672e636f6d6d616e642e763200000000000000",
        '0000000000000000000000000000000000000000000000000000000000000000000000"},"stream":{"events":0,"earli',
        'er":{}},"program":{"frames":[{"phase":"input"}],"locals":{"last_now":0}}}'
    );

    /// @notice The continuation hash of INIT for the command at `seq` stamped `stamp`, whose canonical encoding's
    /// chunks have Merkle root `inputRoot` over `inputLength` bytes and whose seal's encoding hashes to `inputSeal`.
    function hash(uint64 seq, uint64 stamp, bytes32 inputRoot, uint64 inputLength, bytes32 inputSeal)
        external
        pure
        returns (bytes32)
    {
        return keccak256(
            bytes.concat(
                '{"seq":',
                bytes(Strings.toString(seq)),
                ',"ts":',
                bytes(Strings.toString(stamp)),
                ',"input":{"root":"',
                bytes(Strings.toHexString(uint256(inputRoot), 32)),
                '","len":',
                bytes(Strings.toString(inputLength)),
                ',"seal":"',
                bytes(Strings.toHexString(uint256(inputSeal), 32)),
                '"',
                TAIL
            )
        );
    }
}
