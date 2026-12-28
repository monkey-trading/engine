// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {KoalaBear} from "./KoalaBear.sol";

/// @title ProofReader
/// @notice Reads a part of a proof from calldata, front to back. A count is a big-endian integer of the width the
///         part's layout names; a base element four big-endian bytes; an extension element its four coefficients
///         in turn, sixteen bytes; a digest its eight elements packed into one 32-byte big-endian word, element i
///         in bits 32i to 32i + 31. Every element read must be canonical, and reading past the end or leaving bytes
///         unread reverts.
library ProofReader {
    struct Reader {
        /// The calldata offset of the next byte.
        uint256 cursor;
        /// The calldata offset past the last byte.
        uint256 end;
    }

    error Truncated();
    error TrailingBytes();
    error NotCanonical();

    uint256 private constant P = KoalaBear.P;

    function reader(bytes calldata data) internal pure returns (Reader memory r) {
        uint256 position;
        assembly ("memory-safe") {
            position := data.offset
        }
        r.cursor = position;
        r.end = position + data.length;
    }

    /// @notice Reads an unsigned big-endian integer of `bytes_` bytes, at most 32.
    function uintN(Reader memory r, uint256 bytes_) internal pure returns (uint256 v) {
        uint256 position = r.cursor;
        if (position + bytes_ > r.end) revert Truncated();
        assembly ("memory-safe") {
            v := shr(sub(256, mul(8, bytes_)), calldataload(position))
        }
        r.cursor = position + bytes_;
    }

    function u8(Reader memory r) internal pure returns (uint256) {
        return uintN(r, 1);
    }

    function u16(Reader memory r) internal pure returns (uint256) {
        return uintN(r, 2);
    }

    function u32(Reader memory r) internal pure returns (uint256) {
        return uintN(r, 4);
    }

    function word(Reader memory r) internal pure returns (bytes32) {
        return bytes32(uintN(r, 32));
    }

    /// @notice Reads a base element.
    function base(Reader memory r) internal pure returns (uint256 x) {
        x = uintN(r, 4);
        if (x >= P) revert NotCanonical();
    }

    /// @notice Reads an extension element.
    function ext(Reader memory r) internal pure returns (uint256 e) {
        uint256 raw = uintN(r, 16);
        for (uint256 i = 0; i < 4; ++i) {
            uint256 c = (raw >> (96 - 32 * i)) & 0xffffffff;
            if (c >= P) revert NotCanonical();
            e |= c << (64 * i);
        }
    }

    /// @notice Reads `n` extension elements.
    function exts(Reader memory r, uint256 n) internal pure returns (uint256[] memory es) {
        es = new uint256[](n);
        for (uint256 i = 0; i < n; ++i) {
            es[i] = ext(r);
        }
    }

    /// @notice Reads `n` base elements.
    function bases(Reader memory r, uint256 n) internal pure returns (uint256[] memory xs) {
        xs = new uint256[](n);
        for (uint256 i = 0; i < n; ++i) {
            xs[i] = base(r);
        }
    }

    /// @notice Reads a digest.
    function digest(Reader memory r) internal pure returns (uint256 d) {
        d = uintN(r, 32);
        for (uint256 i = 0; i < 8; ++i) {
            if ((d >> (32 * i)) & 0xffffffff >= P) revert NotCanonical();
        }
    }

    /// @notice Reads `n` digests.
    function digests(Reader memory r, uint256 n) internal pure returns (uint256[] memory ds) {
        ds = new uint256[](n);
        for (uint256 i = 0; i < n; ++i) {
            ds[i] = digest(r);
        }
    }

    /// @notice The calldata the reader has yet to read, which the caller then skips with `skip`.
    function remaining(Reader memory r) internal pure returns (uint256) {
        return r.end - r.cursor;
    }

    /// @notice The keccak-256 of the next `length` bytes, which it does not consume.
    function peekHash(Reader memory r, uint256 length) internal pure returns (bytes32 h) {
        uint256 position = r.cursor;
        if (position + length > r.end) revert Truncated();
        assembly ("memory-safe") {
            let m := mload(0x40)
            calldatacopy(m, position, length)
            h := keccak256(m, length)
        }
    }

    /// @notice Reverts unless every byte was read.
    function finish(Reader memory r) internal pure {
        if (r.cursor != r.end) revert TrailingBytes();
    }
}
