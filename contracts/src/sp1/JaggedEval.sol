// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Challenger} from "./Challenger.sol";
import {KoalaBear} from "./KoalaBear.sol";
import {Multilinear} from "./Multilinear.sol";
import {Sumcheck} from "./Sumcheck.sol";

/// @title JaggedEval
/// @notice `slop_jagged::JaggedEvalSumcheckConfig::jagged_evaluation`: the jagged polynomial's value at the row,
///         column and trace points, proven by a sumcheck whose final claim the verifier checks itself, through each
///         column's prefix sums and the branching program (`BranchingProgram::eval`).
library JaggedEval {
    using KoalaBear for uint256;
    using Challenger for Challenger.State;

    error IncorrectShape();
    error JaggedEvaluationFailed();

    /// @notice Checks `p` and returns the jagged polynomial's claimed value.
    /// @param prefixSums Each column's starting index in the trace, the trace's size last.
    /// @param logM The log of the trace's size, rounded up.
    function evaluate(
        Challenger.State memory c,
        Sumcheck.Proof memory p,
        uint256[] memory prefixSums,
        uint256 logM,
        uint256[] memory zRow,
        uint256[] memory zCol,
        uint256[] memory zTrace
    ) internal view returns (uint256 jaggedEval) {
        uint256[] memory zColEq = Multilinear.partialLagrange(zCol);
        jaggedEval = p.claimedSum;
        c.observeExt(jaggedEval);
        if (prefixSums.length == 0) revert IncorrectShape();
        uint256 half = logM + 1;
        Sumcheck.partiallyVerify(p, c, 2 * half, 2);
        if (prefixSums.length - 1 > zColEq.length) revert IncorrectShape();
        (uint256[] memory lower, uint256[] memory upper) = _halves(p.point, half);
        uint256 acc = _columns(prefixSums, zColEq, lower, upper);
        acc = acc.eMul(branchingProgram(zRow, zTrace, lower, upper));
        if (acc != p.eval) revert JaggedEvaluationFailed();
    }

    /// @notice Sum over columns c of eq(z_col, c) eq(t_c ++ t_{c+1}, point): each prefix sum's bits against a half
    ///         of the point, `t_c` against the lower and `t_{c+1}` against the upper.
    function _columns(
        uint256[] memory prefixSums,
        uint256[] memory zColEq,
        uint256[] memory lower,
        uint256[] memory upper
    ) private pure returns (uint256 acc) {
        uint256[][] memory lowerTables = eqTables(lower);
        uint256[][] memory upperTables = eqTables(upper);
        for (uint256 k = 0; k + 1 < prefixSums.length; ++k) {
            uint256 eq =
                eqAt(lowerTables, lower.length, prefixSums[k]).eMul(eqAt(upperTables, upper.length, prefixSums[k + 1]));
            acc = acc.eAdd(zColEq[k].eMul(eq));
        }
    }

    /// @notice The bits of an index an equality table covers.
    uint256 internal constant TABLE_BITS = 7;

    /// @notice `y`'s equality tables: its coordinates from the first in groups of `TABLE_BITS`, the last group the
    ///         rest, each group's table `partial_lagrange` of its coordinates, so that `eq(bits, y)` is the product of
    ///         each group's entry at that group's bits.
    function eqTables(uint256[] memory y) internal pure returns (uint256[][] memory tables) {
        uint256 groups = (y.length + TABLE_BITS - 1) / TABLE_BITS;
        tables = new uint256[][](groups);
        for (uint256 g = 0; g < groups; ++g) {
            uint256 start = g * TABLE_BITS;
            uint256 end = start + TABLE_BITS < y.length ? start + TABLE_BITS : y.length;
            uint256[] memory coordinates = new uint256[](end - start);
            for (uint256 i = start; i < end; ++i) {
                coordinates[i - start] = y[i];
            }
            tables[g] = Multilinear.partialLagrange(coordinates);
        }
    }

    /// @notice `eq(bits(t), y)` from `y`'s tables, `t`'s bits taken as a point of `dimension` coordinates, the most
    ///         significant first (`Point::from_usize`).
    function eqAt(uint256[][] memory tables, uint256 dimension, uint256 t) internal pure returns (uint256 r) {
        r = KoalaBear.ONE;
        uint256 consumed;
        for (uint256 g = 0; g < tables.length; ++g) {
            uint256 width = consumed + TABLE_BITS <= dimension ? TABLE_BITS : dimension - consumed;
            consumed += width;
            r = r.eMul(tables[g][(t >> (dimension - consumed)) & ((1 << width) - 1)]);
        }
    }

    function _halves(uint256[] memory point, uint256 half)
        private
        pure
        returns (uint256[] memory lower, uint256[] memory upper)
    {
        lower = new uint256[](half);
        upper = new uint256[](half);
        for (uint256 i = 0; i < half; ++i) {
            lower[i] = point[i];
            upper[i] = point[half + i];
        }
    }

    /// @notice The coordinate `i` places from the least significant of a big-endian point, zero past its start.
    function _lsb(uint256[] memory point, uint256 i) private pure returns (uint256) {
        return point.length <= i ? 0 : point[point.length - 1 - i];
    }

    /// @notice The branching program's value: the multilinear extension of "index = prefix + row, and index below
    ///         next prefix", read from the least significant bit, by dynamic programming from the last layer back.
    ///         A memory state's index is its carry plus twice its comparison so far; a bit state's is
    ///         8 row + 4 index + 2 prefix + next.
    function branchingProgram(
        uint256[] memory zRow,
        uint256[] memory zIndex,
        uint256[] memory prefix,
        uint256[] memory next
    ) internal pure returns (uint256) {
        uint256 numVars = zIndex.length > zRow.length ? zIndex.length : zRow.length;
        uint256[4] memory results;
        // Success: no carry, and the index below the next prefix.
        results[2] = KoalaBear.ONE;
        uint256[] memory point = new uint256[](4);
        for (uint256 layer = numVars + 1; layer > 0; --layer) {
            point[0] = _lsb(zRow, layer - 1);
            point[1] = _lsb(zIndex, layer - 1);
            point[2] = _lsb(prefix, layer - 1);
            point[3] = _lsb(next, layer - 1);
            uint256[] memory eq = Multilinear.partialLagrange(point);
            uint256[4] memory updated;
            for (uint256 state = 0; state < 4; ++state) {
                uint256[4] memory accum;
                for (uint256 bits = 0; bits < 16; ++bits) {
                    (bool ok, uint256 to) = transition(bits, state);
                    if (ok) accum[to] = accum[to].eAdd(eq[bits]);
                }
                uint256 sum;
                for (uint256 s = 0; s < 4; ++s) {
                    sum = sum.eAdd(accum[s].eMul(results[s]));
                }
                updated[state] = sum;
            }
            results = updated;
        }
        return results[0];
    }

    /// @notice `transition_function`: the next memory state from `state` on reading the bits `bits`, or none when
    ///         the index bit is not the low bit of row + carry + prefix.
    function transition(uint256 bits, uint256 state) internal pure returns (bool ok, uint256 next) {
        uint256 rowBit = (bits >> 3) & 1;
        uint256 indexBit = (bits >> 2) & 1;
        uint256 prefixBit = (bits >> 1) & 1;
        uint256 nextBit = bits & 1;
        uint256 carry = state & 1;
        uint256 comparison = state >> 1;
        uint256 newComparison = indexBit == nextBit ? comparison : nextBit;
        uint256 total = rowBit + carry + prefixBit;
        if (indexBit != (total & 1)) return (false, 0);
        return (true, (total >> 1) | (newComparison << 1));
    }
}
