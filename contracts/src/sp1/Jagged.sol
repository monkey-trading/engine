// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Challenger, IPoseidon2} from "./Challenger.sol";
import {KoalaBear} from "./KoalaBear.sol";
import {Multilinear} from "./Multilinear.sol";
import {ProofReader} from "./ProofReader.sol";
import {Sumcheck} from "./Sumcheck.sol";

/// @title Jagged
/// @notice `slop_jagged::JaggedPcsVerifier::verify_trusted_evaluations` up to the dense commitment's check: the
///         tables' shapes, bound to the commitments; the claim on every column, reduced by a sumcheck to one claim
///         on the stacked trace; and the jagged polynomial's evaluation, by its own sumcheck and the branching
///         program, which `JaggedEval` finishes.
library Jagged {
    using KoalaBear for uint256;
    using ProofReader for ProofReader.Reader;
    using Challenger for Challenger.State;

    /// @notice A `JaggedPcsProof`'s fields before its dense proof, as the layout gives them: a 16-bit count of
    ///         rounds and each round's 16-bit count of tables, each table's 32-bit row and column counts; a 16-bit
    ///         count of original commitments and them; the expected evaluation; the 32-bit maximum log row count
    ///         and log of the trace's size; then the two sumcheck proofs.
    struct Proof {
        uint256[][] rowCounts;
        uint256[][] columnCounts;
        uint256[] originalCommitments;
        uint256 expectedEval;
        uint256 maxLogRowCount;
        uint256 logM;
        Sumcheck.Proof sumcheck;
        Sumcheck.Proof evalSumcheck;
    }

    /// @notice What the jagged evaluation and the dense commitment's check go on from.
    struct Reduced {
        /// The columns' prefix sums, from zero to the trace's size.
        uint256[] prefixSums;
        /// The column point, the trace point the first sumcheck reduced to, and its claim.
        uint256[] zCol;
        uint256[] zTrace;
        uint256 traceClaim;
        /// Each round's area with its padding, for the dense commitment.
        uint256[] totalAreas;
    }

    error IncorrectShape();
    error BaseFieldOverflow();
    error InvalidPrefixSums();
    error AreaOutOfBounds();
    error IncorrectTableSizes();
    error SumcheckClaimMismatch();
    error MonotonicityCheckFailed();

    function read(ProofReader.Reader memory r) internal pure returns (Proof memory p) {
        uint256 rounds = r.u16();
        p.rowCounts = new uint256[][](rounds);
        p.columnCounts = new uint256[][](rounds);
        for (uint256 i = 0; i < rounds; ++i) {
            uint256 tables = r.u16();
            p.rowCounts[i] = new uint256[](tables);
            p.columnCounts[i] = new uint256[](tables);
            for (uint256 j = 0; j < tables; ++j) {
                p.rowCounts[i][j] = r.u32();
                p.columnCounts[i][j] = r.u32();
            }
        }
        p.originalCommitments = r.digests(r.u16());
        p.expectedEval = r.ext();
        p.maxLogRowCount = r.u32();
        p.logM = r.u32();
        p.sumcheck = Sumcheck.read(r);
        p.evalSumcheck = Sumcheck.read(r);
    }

    /// @notice Checks the tables' shapes against the commitments and the claims, samples the column point, and
    ///         checks the first sumcheck.
    /// @param commitments The commitments the claims are on: the preprocessed and the main trace's.
    /// @param zRow The point the claims are at, of `maxLogRowCount` coordinates.
    /// @param claims Each round's column claims, in order.
    function reduce(
        IPoseidon2 hasher,
        Challenger.State memory c,
        Proof memory p,
        uint256[] memory commitments,
        uint256[] memory zRow,
        uint256[][] memory claims,
        uint256 maxLogRowCount,
        uint256 logStackingHeight
    ) internal view returns (Reduced memory out) {
        if (
            p.rowCounts.length == 0 || p.rowCounts.length != commitments.length || claims.length != commitments.length
                || p.originalCommitments.length != commitments.length || p.maxLogRowCount != maxLogRowCount
                || maxLogRowCount >= 30 || p.logM >= 30 || zRow.length != maxLogRowCount
        ) revert IncorrectShape();
        uint256 columns = _checkRounds(p, claims, maxLogRowCount, logStackingHeight);
        out.prefixSums = _prefixSums(p, columns);
        uint256 total = out.prefixSums[columns];
        if (p.logM != _log2Ceil(total)) revert IncorrectShape();
        out.zCol = c.samplePoint(_log2Ceil(columns));
        _checkTableSizes(hasher, p, commitments);
        out.totalAreas = _checkPadding(p, maxLogRowCount, logStackingHeight);
        if (Multilinear.evaluate(_columnClaims(p, claims, out.zCol.length), out.zCol) != p.sumcheck.claimedSum) {
            revert SumcheckClaimMismatch();
        }
        Sumcheck.partiallyVerify(p.sumcheck, c, _log2Ceil(total), 2);
        _checkMonotone(out.prefixSums, p.logM);
        out.zTrace = p.sumcheck.point;
        out.traceClaim = p.sumcheck.eval;
    }

    /// @notice Checks each round's tables: at least two, counts within the field, the real columns one for each
    ///         claim, and the two padding tables' column counts; and the trace's area. Returns the column count.
    function _checkRounds(Proof memory p, uint256[][] memory claims, uint256 maxLogRowCount, uint256 logStackingHeight)
        private
        pure
        returns (uint256 columns)
    {
        uint256 maxAddedColumns = _max(_divCeil((1 << logStackingHeight) - 1, 1 << maxLogRowCount), 1);
        uint256 prefix;
        for (uint256 i = 0; i < p.rowCounts.length; ++i) {
            uint256[] memory rc = p.rowCounts[i];
            uint256[] memory cc = p.columnCounts[i];
            uint256 n = rc.length;
            if (n < 2) revert IncorrectShape();
            if (n >= KoalaBear.P) revert BaseFieldOverflow();
            uint256 real;
            for (uint256 j = 0; j < n; ++j) {
                if (rc[j] >= KoalaBear.P || cc[j] >= KoalaBear.P) revert BaseFieldOverflow();
                if (j < n - 2) real += cc[j];
                prefix += rc[j] * cc[j];
            }
            if (real != claims[i].length) revert IncorrectShape();
            if (cc[n - 2] + 1 > maxAddedColumns || cc[n - 1] != 1) revert IncorrectShape();
            columns += real + cc[n - 2] + 1;
        }
        if (prefix >= 1 << 30) revert AreaOutOfBounds();
    }

    /// @notice The claim on every column, padded to 2^`variables`: the real columns' claims, each round followed by
    ///         its padding columns' zeros.
    function _columnClaims(Proof memory p, uint256[][] memory claims, uint256 variables)
        private
        pure
        returns (uint256[] memory columnClaims)
    {
        columnClaims = new uint256[](1 << variables);
        uint256 position;
        for (uint256 i = 0; i < claims.length; ++i) {
            for (uint256 j = 0; j < claims[i].length; ++j) {
                columnClaims[position++] = claims[i][j];
            }
            position += p.columnCounts[i][p.columnCounts[i].length - 2] + 1;
        }
    }

    /// @notice Every prefix sum is at least the one before it. SP1 checks `full_geq(t_c, t_{c+1}) == 1` on their
    ///         bits as points of `logM + 1` coordinates; on bits, `full_geq` is 1 exactly when the second number is at
    ///         least the first, so the check compares the numbers those bits hold.
    function _checkMonotone(uint256[] memory prefixSums, uint256 logM) private pure {
        if (logM + 1 >= 31) revert IncorrectShape();
        uint256 mask = (1 << (logM + 1)) - 1;
        for (uint256 k = 0; k + 1 < prefixSums.length; ++k) {
            if (prefixSums[k + 1] & mask < prefixSums[k] & mask) revert MonotonicityCheckFailed();
        }
    }

    /// @notice Every column's starting index in the trace, and the trace's size last.
    function _prefixSums(Proof memory p, uint256 columns) private pure returns (uint256[] memory sums) {
        sums = new uint256[](columns + 1);
        uint256 k;
        uint256 running;
        for (uint256 i = 0; i < p.rowCounts.length; ++i) {
            for (uint256 j = 0; j < p.rowCounts[i].length; ++j) {
                for (uint256 m = 0; m < p.columnCounts[i][j]; ++m) {
                    sums[k++] = running;
                    running += p.rowCounts[i][j];
                }
            }
        }
        sums[k] = running;
    }

    /// @notice Each commitment is its round's original commitment compressed with the hash of the round's table
    ///         count, row counts and column counts.
    function _checkTableSizes(IPoseidon2 hasher, Proof memory p, uint256[] memory commitments) private view {
        for (uint256 i = 0; i < commitments.length; ++i) {
            uint256 n = p.rowCounts[i].length;
            uint256[] memory counts = new uint256[](1 + 2 * n);
            counts[0] = n;
            for (uint256 j = 0; j < n; ++j) {
                counts[1 + j] = p.rowCounts[i][j];
                counts[1 + n + j] = p.columnCounts[i][j];
            }
            if (hasher.compress(p.originalCommitments[i], hasher.hash(counts)) != commitments[i]) {
                revert IncorrectTableSizes();
            }
        }
    }

    /// @notice Checks each round's two padding tables pad its area to a multiple of the stacking height, and
    ///         returns each round's padded area.
    function _checkPadding(Proof memory p, uint256 maxLogRowCount, uint256 logStackingHeight)
        private
        pure
        returns (uint256[] memory totalAreas)
    {
        uint256 rounds = p.rowCounts.length;
        totalAreas = new uint256[](rounds);
        uint256 maxRows = 1 << maxLogRowCount;
        for (uint256 i = 0; i < rounds; ++i) {
            uint256[] memory rc = p.rowCounts[i];
            uint256[] memory cc = p.columnCounts[i];
            uint256 n = rc.length;
            uint256 area;
            for (uint256 j = 0; j < n - 2; ++j) {
                area += rc[j] * cc[j];
            }
            if (area == 0 || area >= 1 << 30) revert AreaOutOfBounds();
            uint256 stacking = 1 << logStackingHeight;
            uint256 addedValues = _divCeil(area, stacking) * stacking - area;
            uint256 addedColumns = _max(_divCeil(addedValues, maxRows), 1);
            if (
                cc[n - 2] + 1 != addedColumns || cc[n - 1] != 1 || rc[n - 2] != maxRows
                    || rc[n - 1] != addedValues - (addedColumns - 1) * maxRows
            ) revert IncorrectShape();
            for (uint256 j = 0; j < n; ++j) {
                if (rc[j] > maxRows) revert IncorrectShape();
            }
            totalAreas[i] = area + addedValues;
        }
    }

    function _divCeil(uint256 a, uint256 b) private pure returns (uint256) {
        return (a + b - 1) / b;
    }

    function _max(uint256 a, uint256 b) private pure returns (uint256) {
        return a > b ? a : b;
    }

    /// @notice The least k with 2^k at least `n` (`log2_ceil_usize`), zero for zero and one.
    function _log2Ceil(uint256 n) internal pure returns (uint256 k) {
        while ((1 << k) < n) {
            ++k;
        }
    }
}
