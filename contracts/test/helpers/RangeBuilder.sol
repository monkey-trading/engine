// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "../../src/Availability.sol";
import {VM} from "../mocks/MockPqVerifier.sol";

/// @notice Command entries, their identities and prefix points as the trading server computes them
/// (`crates/node/src/log/commitment.rs`, `log/points.rs`), and the pieces and bounds `Availability` takes.
library RangeBuilder {
    uint256 internal constant CHUNK = 65_536;

    /// @notice A tick command's canonical entry at `seq`.
    function tick(uint64 seq) internal pure returns (bytes memory) {
        return
            bytes.concat('{"seq":', bytes(VM.toString(seq)), ',"ts":1800000000000,"cmd":{"type":"tick"},"events":[]}');
    }

    /// @notice A command's canonical entry at `seq` of exactly `length` bytes, its rejection reason padded out.
    function sized(uint64 seq, uint256 length) internal pure returns (bytes memory entry) {
        bytes memory head = bytes.concat(
            '{"seq":',
            bytes(VM.toString(seq)),
            ',"ts":1800000000000,"cmd":{"type":"tick"},"events":[{"type":"admin_rejected","reason":"'
        );
        bytes memory tail = '"}]}';
        require(length > head.length + tail.length, "too short");
        bytes memory reason = new bytes(length - head.length - tail.length);
        for (uint256 i; i < reason.length; ++i) {
            reason[i] = "x";
        }
        entry = bytes.concat(head, reason, tail);
    }

    /// @notice The v2 command identity: SHA-256 chained over `entry`'s 64 KiB chunks after `engine.log.command.v2`.
    function identity(bytes memory entry) internal pure returns (bytes32 hash) {
        uint256 first = entry.length < CHUNK ? entry.length : CHUNK;
        hash = sha256(bytes.concat("engine.log.command.v2", slice(entry, 0, first)));
        for (uint256 at = CHUNK; at < entry.length; at += CHUNK) {
            uint256 end = at + CHUNK < entry.length ? at + CHUNK : entry.length;
            hash = sha256(bytes.concat(hash, slice(entry, at, end)));
        }
    }

    /// @notice The v1 command identity: SHA-256 of `engine.log.command.v1 ‖ entry`.
    function identityV1(bytes memory entry) internal pure returns (bytes32) {
        return sha256(bytes.concat("engine.log.command.v1", entry));
    }

    /// @notice The command prefix after `prefix` extended by `id`.
    function extend(bytes32 prefix, bytes32 id) internal pure returns (bytes32) {
        return sha256(abi.encodePacked("engine.log.command-prefix.v1", prefix, id));
    }

    /// @notice A point's leaf.
    function leaf(Availability.Point memory point) internal pure returns (bytes32) {
        return keccak256(abi.encodePacked("engine.checkpoint.point.v1", point.seq, point.prefix));
    }

    /// @notice The tree over `points`' leaves, padded with zero words to a power of two.
    function tree(Availability.Point[] memory points) internal pure returns (bytes32) {
        bytes32[] memory level = _leaves(points);
        while (level.length > 1) {
            level = _up(level);
        }
        return level[0];
    }

    /// @notice The points root over `points`.
    function root(Availability.Point[] memory points) internal pure returns (bytes32) {
        return keccak256(abi.encodePacked("engine.checkpoint.points.v1", uint64(points.length), tree(points)));
    }

    /// @notice The path of siblings from point `index`'s leaf up.
    function path(Availability.Point[] memory points, uint256 index) internal pure returns (bytes32[] memory siblings) {
        bytes32[] memory level = _leaves(points);
        uint256 depth;
        while ((uint256(1) << depth) < level.length) ++depth;
        siblings = new bytes32[](depth);
        for (uint256 i; i < depth; ++i) {
            siblings[i] = level[index ^ 1];
            level = _up(level);
            index >>= 1;
        }
    }

    /// @notice The bounds of the range from point `index`, or of the last range when `index` is past it.
    function bounds(Availability.Point[] memory points, uint256 index)
        internal
        pure
        returns (Availability.Bounds memory)
    {
        uint256 last = points.length - 1;
        if (index >= last) index = last - 1;
        return Availability.Bounds(
            uint64(points.length),
            tree(points),
            points[index],
            path(points, index),
            points[index + 1],
            path(points, index + 1),
            path(points, 0),
            path(points, last)
        );
    }

    /// @notice The pieces of `entries` as `publish` takes them, each v2 entry in its 64 KiB chunks.
    function pieces(bytes[] memory entries) internal pure returns (bytes memory out) {
        for (uint256 i; i < entries.length; ++i) {
            bytes memory entry = entries[i];
            for (uint256 at; at < entry.length; at += CHUNK) {
                uint256 end = at + CHUNK < entry.length ? at + CHUNK : entry.length;
                out = bytes.concat(out, piece(end == entry.length ? 0x01 : 0x00, slice(entry, at, end)));
            }
        }
    }

    /// @notice One piece: `flags`, the three-byte length and `data`.
    function piece(uint8 flags, bytes memory data) internal pure returns (bytes memory) {
        return abi.encodePacked(flags, uint24(data.length), data);
    }

    /// @notice `data[from:to]`.
    function slice(bytes memory data, uint256 from, uint256 to) internal pure returns (bytes memory out) {
        out = new bytes(to - from);
        for (uint256 i; i < out.length; ++i) {
            out[i] = data[from + i];
        }
    }

    function _leaves(Availability.Point[] memory points) private pure returns (bytes32[] memory level) {
        uint256 width = 1;
        while (width < points.length) width <<= 1;
        level = new bytes32[](width);
        for (uint256 i; i < points.length; ++i) {
            level[i] = leaf(points[i]);
        }
    }

    function _up(bytes32[] memory level) private pure returns (bytes32[] memory next) {
        next = new bytes32[](level.length / 2);
        for (uint256 i; i < next.length; ++i) {
            next[i] = keccak256(abi.encode(level[2 * i], level[2 * i + 1]));
        }
    }
}
