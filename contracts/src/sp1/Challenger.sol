// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {KoalaBear} from "./KoalaBear.sol";

/// @notice What the challenger calls: SP1's Poseidon2 permutation (`generated/Poseidon2KoalaBear.sol`).
interface IPoseidon2 {
    function permute(uint256[16] calldata input) external view returns (uint256[16] memory output);
    function compress(uint256 left, uint256 right) external view returns (uint256);
    function hash(uint256[] calldata elements) external view returns (uint256 digest);
    function walk(uint256 leaf, uint256 index, uint256[] calldata siblings)
        external
        view
        returns (uint256 root, uint256 rest);
}

/// @title Challenger
/// @notice SP1 6.10's Fiat-Shamir transcript: p3's `DuplexChallenger<KoalaBear, Poseidon2, 16, 8>`, with
///         `slop_challenger`'s observations of slices and p3's proof-of-work check.
/// @notice Observing clears what was sampled and buffers the element; eight buffered elements overwrite the
///         state's first eight lanes and permute it. Sampling first permutes when anything is buffered or nothing
///         is left to sample, then takes the state's rate lanes from the last to the first.
library Challenger {
    using KoalaBear for uint256;

    /// @notice A challenger in memory, and the permutation it calls.
    struct State {
        uint256[16] sponge;
        uint256[8] input;
        uint256 inputLength;
        uint256[8] output;
        uint256 outputLength;
        IPoseidon2 hasher;
    }

    uint256 internal constant RATE = 8;

    /// @notice A fresh challenger: every lane zero.
    function fresh(IPoseidon2 hasher) internal pure returns (State memory c) {
        c.hasher = hasher;
    }

    error HasherFailed();

    /// @notice Permutes the sixteen words at `state` in place by `hasher`, allocating nothing.
    function permuteInPlace(IPoseidon2 hasher, uint256[16] memory state) internal view {
        bytes4 selector = IPoseidon2.permute.selector;
        bool ok;
        assembly ("memory-safe") {
            let input := mload(0x40)
            mstore(input, selector)
            mcopy(add(input, 4), state, 512)
            ok := staticcall(gas(), hasher, input, 516, state, 512)
            ok := and(ok, eq(returndatasize(), 512))
        }
        if (!ok) revert HasherFailed();
    }

    function _duplex(State memory c) private view {
        for (uint256 i = 0; i < c.inputLength; ++i) {
            c.sponge[i] = c.input[i];
        }
        c.inputLength = 0;
        permuteInPlace(c.hasher, c.sponge);
        for (uint256 i = 0; i < RATE; ++i) {
            c.output[i] = c.sponge[i];
        }
        c.outputLength = RATE;
    }

    /// @notice Observes a base element.
    function observe(State memory c, uint256 x) internal view {
        c.outputLength = 0;
        c.input[c.inputLength++] = x;
        if (c.inputLength == RATE) _duplex(c);
    }

    /// @notice Observes an extension element, its coefficients from the first.
    function observeExt(State memory c, uint256 e) internal view {
        for (uint256 i = 0; i < 4; ++i) {
            observe(c, KoalaBear.coeff(e, i));
        }
    }

    /// @notice Observes a digest, its elements from the first.
    function observeDigest(State memory c, uint256 d) internal view {
        for (uint256 i = 0; i < 8; ++i) {
            observe(c, (d >> (32 * i)) & 0xffffffff);
        }
    }

    /// @notice Samples a base element.
    function sample(State memory c) internal view returns (uint256) {
        if (c.inputLength != 0 || c.outputLength == 0) _duplex(c);
        return c.output[--c.outputLength];
    }

    /// @notice Samples an extension element, its coefficients from the first.
    function sampleExt(State memory c) internal view returns (uint256) {
        uint256 c0 = sample(c);
        uint256 c1 = sample(c);
        uint256 c2 = sample(c);
        uint256 c3 = sample(c);
        return KoalaBear.ext(c0, c1, c2, c3);
    }

    /// @notice Samples the low `bits` bits of a base element.
    function sampleBits(State memory c, uint256 bits) internal view returns (uint256) {
        return sample(c) & ((1 << bits) - 1);
    }

    /// @notice Whether `witness` is a proof of work of `bits` bits: observed, it makes the next sample's low
    ///         `bits` bits zero.
    function checkWitness(State memory c, uint256 bits, uint256 witness) internal view returns (bool) {
        observe(c, witness);
        return sampleBits(c, bits) == 0;
    }

    /// @notice Samples a point of `n` extension coordinates, the first sampled first
    ///         (`MultilinearPcsChallenger::sample_point`).
    function samplePoint(State memory c, uint256 n) internal view returns (uint256[] memory point) {
        point = new uint256[](n);
        for (uint256 i = 0; i < n; ++i) {
            point[i] = sampleExt(c);
        }
    }

    /// @notice The challenger packed for a run's state: the sponge's lanes in two words, the buffered input in the
    ///         third and the buffered output in the fourth, element i in bits 32i to 32i + 31. The input never holds
    ///         eight elements, since the eighth permutes, so the third word's top byte holds the two lengths, the
    ///         input's in its low four bits and the output's in its high four.
    function pack(State memory c) internal pure returns (uint256[4] memory words) {
        for (uint256 i = 0; i < 8; ++i) {
            words[0] |= c.sponge[i] << (32 * i);
            words[1] |= c.sponge[8 + i] << (32 * i);
            if (i < c.inputLength) words[2] |= c.input[i] << (32 * i);
            if (i < c.outputLength) words[3] |= c.output[i] << (32 * i);
        }
        words[2] |= (c.inputLength | (c.outputLength << 4)) << 248;
    }

    /// @notice The challenger `pack` packed, calling `hasher`.
    function unpack(uint256[4] memory words, IPoseidon2 hasher) internal pure returns (State memory c) {
        c.hasher = hasher;
        c.inputLength = (words[2] >> 248) & 0xf;
        c.outputLength = words[2] >> 252;
        for (uint256 i = 0; i < 8; ++i) {
            c.sponge[i] = (words[0] >> (32 * i)) & 0xffffffff;
            c.sponge[8 + i] = (words[1] >> (32 * i)) & 0xffffffff;
            if (i < c.inputLength) c.input[i] = (words[2] >> (32 * i)) & 0xffffffff;
            if (i < c.outputLength) c.output[i] = (words[3] >> (32 * i)) & 0xffffffff;
        }
    }
}
