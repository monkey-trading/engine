// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "../../src/Availability.sol";
import {VM} from "../mocks/MockPqVerifier.sol";
import {RangeBuilder} from "./RangeBuilder.sol";

/// @notice A command as a replay dispute names it: its canonical `{"seq":..,"ts":..,"cmd":..}` encoding, its seal's,
/// the log entry the trading server writes for it (`crates/core/src/machine/digest.rs`) and its input commitment I
/// (`crates/core/src/machine/input.rs`).
library CommandBuilder {
    uint256 internal constant CHUNK = 65_536;
    /// @notice The seal every built command carries, in a v2 seal's shape.
    bytes internal constant SEAL =
        '{"domain":{"chain_id":42161,"vault":"0x0000000000000000000000000000000000000001"},"signer":"0x0000000000000000000000000000000000000002","signature":"0x01","epoch":1}';

    /// @notice A tick's canonical encoding at `seq` stamped `ts`, with a reference of `padding` bytes so it is as long as
    /// a test needs.
    function sequenced(uint64 seq, uint64 ts, uint256 padding) internal pure returns (bytes memory) {
        bytes memory head = bytes.concat('{"seq":', bytes(VM.toString(seq)), ',"ts":', bytes(VM.toString(ts)));
        if (padding == 0) return bytes.concat(head, ',"cmd":{"type":"tick"}}');
        bytes memory filler = new bytes(padding);
        for (uint256 i; i < padding; ++i) {
            filler[i] = "x";
        }
        return bytes.concat(head, ',"cmd":{"type":"deposit","chain_ref":"', filler, '"}}');
    }

    /// @notice The log entry of `command` with no events and `seal`: the encoding but its closing brace, the empty
    /// events list, the seal and the brace.
    function entry(bytes memory command, bytes memory seal) internal pure returns (bytes memory) {
        return bytes.concat(RangeBuilder.slice(command, 0, command.length - 1), ',"events":[]', ',"seal":', seal, "}");
    }

    /// @notice The input commitment of `command` sealed by `seal`, as Availability takes it.
    function input(bytes memory command, bytes memory seal) internal pure returns (Availability.Input memory) {
        return Availability.Input(root(command), uint64(command.length), keccak256(seal), uint32(seal.length));
    }

    /// @notice I's root: the keccak Merkle root over `command`'s 64 KiB chunks, each leaf `keccak(0x00 ‖ chunk)`, each
    /// node `keccak(0x01 ‖ left ‖ right)`, the leaves padded with zero words to a power of two.
    function root(bytes memory command) internal pure returns (bytes32) {
        uint256 count = (command.length + CHUNK - 1) / CHUNK;
        uint256 width = 1;
        while (width < count) width <<= 1;
        bytes32[] memory level = new bytes32[](width);
        for (uint256 i; i < count; ++i) {
            uint256 end = (i + 1) * CHUNK < command.length ? (i + 1) * CHUNK : command.length;
            level[i] = keccak256(bytes.concat(hex"00", RangeBuilder.slice(command, i * CHUNK, end)));
        }
        while (level.length > 1) {
            bytes32[] memory next = new bytes32[](level.length / 2);
            for (uint256 i; i < next.length; ++i) {
                next[i] = keccak256(abi.encodePacked(uint8(1), level[2 * i], level[2 * i + 1]));
            }
            level = next;
        }
        return level[0];
    }

    /// @notice The chunks of `entry_` from chunk `from` up to `to`, as `publishCommand` takes them, the last ending the
    /// entry when `to` is its chunk count.
    function chunks(bytes memory entry_, uint256 from, uint256 to) internal pure returns (bytes memory out) {
        uint256 count = (entry_.length + CHUNK - 1) / CHUNK;
        for (uint256 i = from; i < to; ++i) {
            uint256 end = (i + 1) * CHUNK < entry_.length ? (i + 1) * CHUNK : entry_.length;
            out = bytes.concat(
                out, RangeBuilder.piece(i + 1 == count ? 0x01 : 0x00, RangeBuilder.slice(entry_, i * CHUNK, end))
            );
        }
    }

    /// @notice How many 64 KiB chunks `entry_` takes.
    function count(bytes memory entry_) internal pure returns (uint256) {
        return (entry_.length + CHUNK - 1) / CHUNK;
    }
}
