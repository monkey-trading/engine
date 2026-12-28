// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Challenger, IPoseidon2} from "./Challenger.sol";
import {KoalaBear} from "./KoalaBear.sol";
import {ProofReader} from "./ProofReader.sol";
import {CompressShape} from "./generated/CompressShape.sol";

/// @title Header
/// @notice The start of SP1 6.10's compressed verification (`SP1CompressedVerifier::verify_compressed` and the
///         first part of `ShardVerifier::verify_shard`): the compress verifying key, observed and proven a member of
///         the recursion keys' tree; the recursion public values, checked to complete a run of the program the
///         session names with the statement's SHA-256 as its committed digest; the main commitment; and each chip's
///         height, observed with its name.
/// @notice Layout: the key's preprocessed commitment, its three start-pc elements, its global cumulative sum's
///         fourteen elements and its untrusted-programs flag; the key's tree path, a 32-bit index, a 16-bit count
///         and the siblings; a 16-bit count of public values and them; the main commitment; a 16-bit count of
///         chips and each chip's 8-bit name length, name, 16-bit count of height bits and the bits, most
///         significant first.
/// @dev A height's bits must be 0 or 1 and, with the top bit set, the rest zero: SP1 checks both in its zerocheck,
///      after the transcript this checks them before; every proof that passes one passes the other.
library Header {
    using ProofReader for ProofReader.Reader;
    using Challenger for Challenger.State;

    /// @notice What the rest of the verification reads from the header.
    struct Out {
        uint256 preprocessedCommitment;
        uint256 mainCommitment;
        /// Each chip's height, the chips in `CompressShape`'s order.
        uint256[] heights;
        /// The keccak-256 of the public values, each as a word, for the constraints that read them.
        bytes32 publicValuesHash;
    }

    error InvalidPublicValues();
    error NonZeroExitCode();
    error PublicValuesDigestMismatch();
    error InvalidVkey();
    error VkRootMismatch();
    error NotComplete();
    error ProgramMismatch();
    error CommittedDigestMismatch();
    error InvalidShape();
    error InvalidHeightBitDecomposition();
    error HeightTooLarge();

    /// @notice Reads and checks the header, observing what SP1 observes before the GKR proof.
    /// @param program The program's verifying key hash as the SP1 SDK's `bytes32` gives it: its eight elements,
    ///        31 bits each, the first most significant.
    /// @param statementDigest The SHA-256 of the statement, the program's public values.
    function check(
        IPoseidon2 hasher,
        Challenger.State memory c,
        ProofReader.Reader memory r,
        bytes32 program,
        bytes32 statementDigest
    ) internal view returns (Out memory out) {
        out.preprocessedCommitment = _verifyingKey(hasher, c, r);
        uint256[] memory pv = r.bases(r.u16());
        _checkPublicValues(hasher, pv, program, statementDigest);
        out.publicValuesHash = keccak256(abi.encodePacked(pv));
        for (uint256 i = 0; i < pv.length; ++i) {
            c.observe(pv[i]);
        }
        out.mainCommitment = r.digest();
        c.observeDigest(out.mainCommitment);
        uint256 chips = r.u16();
        if (chips != CompressShape.NUM_CHIPS) revert InvalidShape();
        c.observe(chips);
        out.heights = new uint256[](chips);
        for (uint256 i = 0; i < chips; ++i) {
            bytes memory name = _name(r);
            if (keccak256(name) != keccak256(CompressShape.name(i))) revert InvalidShape();
            out.heights[i] = _height(r);
            c.observe(out.heights[i]);
            c.observe(name.length);
            for (uint256 j = 0; j < name.length; ++j) {
                c.observe(uint8(name[j]));
            }
        }
    }

    /// @notice Reads the compress verifying key, observes it as `MachineVerifyingKey::observe_into` does, checks
    ///         its tree path to the recursion keys' root, and returns its preprocessed commitment.
    function _verifyingKey(IPoseidon2 hasher, Challenger.State memory c, ProofReader.Reader memory r)
        private
        view
        returns (uint256 preprocessed)
    {
        preprocessed = r.digest();
        // The key hash's inputs: the commitment's eight elements, the start pc, the sum's x and y, the flag.
        uint256[] memory inputs = new uint256[](26);
        for (uint256 i = 0; i < 8; ++i) {
            inputs[i] = (preprocessed >> (32 * i)) & 0xffffffff;
        }
        for (uint256 i = 8; i < 26; ++i) {
            inputs[i] = r.base();
        }
        c.observeDigest(preprocessed);
        for (uint256 i = 8; i < 26; ++i) {
            c.observe(inputs[i]);
        }
        for (uint256 i = 0; i < 6; ++i) {
            c.observe(0);
        }
        uint256 index = r.u32();
        uint256[] memory path = r.digests(r.u16());
        uint256 keys = CompressShape.VK_NUM_KEYS;
        uint256 height;
        while ((1 << height) < keys) {
            ++height;
        }
        if (keys == 0 || path.length != height || index >= keys) revert InvalidVkey();
        (uint256 root,) = hasher.walk(hasher.hash(inputs), _reverseBits(index, height), path);
        if (root != CompressShape.VK_ROOT) revert InvalidVkey();
    }

    function _checkPublicValues(IPoseidon2 hasher, uint256[] memory pv, bytes32 program, bytes32 statementDigest)
        private
        view
    {
        if (pv.length != CompressShape.NUM_PUBLIC_VALUES || pv.length < CompressShape.MACHINE_PUBLIC_VALUES) {
            revert InvalidPublicValues();
        }
        for (uint256 i = CompressShape.MACHINE_PUBLIC_VALUES; i < pv.length; ++i) {
            if (pv[i] != 0) revert InvalidPublicValues();
        }
        if (pv[CompressShape.PV_EXIT_CODE] != 0) revert NonZeroExitCode();
        uint256[] memory hashed = new uint256[](CompressShape.NUM_PV_ELMS_TO_HASH);
        for (uint256 i = 0; i < hashed.length; ++i) {
            hashed[i] = pv[i];
        }
        if (hasher.hash(hashed) != _pack(pv, CompressShape.PV_DIGEST)) revert PublicValuesDigestMismatch();
        if (_pack(pv, CompressShape.PV_VK_ROOT) != CompressShape.VK_ROOT) revert VkRootMismatch();
        if (pv[CompressShape.PV_IS_COMPLETE] != 1) revert NotComplete();
        for (uint256 i = 0; i < 8; ++i) {
            if (pv[CompressShape.PV_SP1_VK_DIGEST + i] != (uint256(program) >> (31 * (7 - i))) & 0x7fffffff) {
                revert ProgramMismatch();
            }
        }
        if (uint256(program) >> 248 != 0) revert ProgramMismatch();
        // The committed digest's 32 elements, each read as its low byte as SP1 reads it, are the statement's SHA-256.
        for (uint256 i = 0; i < 32; ++i) {
            if ((pv[CompressShape.PV_COMMITTED_VALUE_DIGEST + i] & 0xff) != uint8(statementDigest[i])) {
                revert CommittedDigestMismatch();
            }
        }
    }

    /// @notice The eight public values from `offset`, packed as a digest.
    function _pack(uint256[] memory pv, uint256 offset) private pure returns (uint256 d) {
        for (uint256 i = 0; i < 8; ++i) {
            d |= pv[offset + i] << (32 * i);
        }
    }

    function _name(ProofReader.Reader memory r) private pure returns (bytes memory name) {
        name = new bytes(r.u8());
        for (uint256 i = 0; i < name.length; ++i) {
            name[i] = bytes1(uint8(r.u8()));
        }
    }

    /// @notice Reads a chip's height bits, most significant first, and returns the height.
    function _height(ProofReader.Reader memory r) private pure returns (uint256 height) {
        uint256 n = r.u16();
        if (n != CompressShape.MAX_LOG_ROW_COUNT + 1 || n >= 30) revert InvalidShape();
        uint256 top = r.base();
        if (top > 1) revert InvalidHeightBitDecomposition();
        height = top;
        for (uint256 i = 1; i < n; ++i) {
            uint256 bit = r.base();
            if (bit > 1) revert InvalidHeightBitDecomposition();
            if (bit == 1 && top == 1) revert HeightTooLarge();
            height = 2 * height + bit;
        }
    }

    function _reverseBits(uint256 index, uint256 bits) private pure returns (uint256 reversed) {
        for (uint256 i = 0; i < bits; ++i) {
            reversed = (reversed << 1) | ((index >> i) & 1);
        }
    }
}
