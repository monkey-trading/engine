// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {KoalaBear} from "./KoalaBear.sol";

/// @title Multilinear
/// @notice `slop_multilinear`'s evaluations over points of extension elements. A point's first coordinate is
///         the most significant bit of an index into a table of evaluations (`Point`, big-endian).
library Multilinear {
    using KoalaBear for uint256;

    error DimensionMismatch();

    /// @notice `eq(x, y)`, the product over coordinates of `2xy + 1 - x - y` (`Mle::full_lagrange_eval`).
    function fullLagrangeEval(uint256[] memory x, uint256[] memory y) internal pure returns (uint256 r) {
        if (x.length != y.length) revert DimensionMismatch();
        r = KoalaBear.ONE;
        for (uint256 i = 0; i < x.length; ++i) {
            uint256 xy = x[i].eMul(y[i]);
            r = r.eMul(xy.eAdd(xy).eAddBase(1).eSub(x[i]).eSub(y[i]));
        }
    }

    /// @notice `eq(b, y)` for a point `b` of base elements, each 0 or 1 in a valid proof but taken as given.
    function fullLagrangeEvalBase(uint256[] memory b, uint256[] memory y) internal pure returns (uint256 r) {
        if (b.length != y.length) revert DimensionMismatch();
        r = KoalaBear.ONE;
        for (uint256 i = 0; i < b.length; ++i) {
            // 2 b y + 1 - b - y = b (2y - 1) + (1 - y).
            uint256 oneMinusY = y[i].eOneMinus();
            r = r.eMul(y[i].eAdd(y[i]).eSubBase(1).eMulBase(b[i]).eAdd(oneMinusY));
        }
    }

    /// @notice The multilinear extension of "index at least threshold" at `y`, for a threshold given by its bits
    ///         `t`, most significant first (`slop_multilinear::full_geq`).
    function fullGeq(uint256[] memory t, uint256[] memory y) internal pure returns (uint256 acc) {
        if (t.length != y.length) revert DimensionMismatch();
        acc = KoalaBear.ONE;
        for (uint256 k = t.length; k > 0; --k) {
            uint256 x = t[k - 1];
            uint256 yk = y[k - 1];
            uint256 oneMinusX = KoalaBear.sub(1, x);
            // ((1 - y)(1 - x) + y x) acc + y (1 - x).
            uint256 factor = yk.eOneMinus().eMulBase(oneMinusX).eAdd(yk.eMulBase(x));
            acc = factor.eMul(acc).eAdd(yk.eMulBase(oneMinusX));
        }
    }

    /// @notice `fullGeq` for a threshold and a point both of base elements: its value in the base field.
    function fullGeqBase(uint256[] memory t, uint256[] memory y) internal pure returns (uint256 acc) {
        if (t.length != y.length) revert DimensionMismatch();
        acc = 1;
        for (uint256 k = t.length; k > 0; --k) {
            uint256 x = t[k - 1];
            uint256 yk = y[k - 1];
            uint256 oneMinusX = KoalaBear.sub(1, x);
            uint256 factor = KoalaBear.add(KoalaBear.mul(KoalaBear.sub(1, yk), oneMinusX), KoalaBear.mul(yk, x));
            acc = KoalaBear.add(KoalaBear.mul(factor, acc), KoalaBear.mul(yk, oneMinusX));
        }
    }

    /// @notice The table of `eq(i, z)` over every index i below 2^n (`partial_lagrange`).
    function partialLagrange(uint256[] memory z) internal pure returns (uint256[] memory evals) {
        evals = new uint256[](1 << z.length);
        evals[0] = KoalaBear.ONE;
        uint256 size = 1;
        for (uint256 i = 0; i < z.length; ++i) {
            // Index j of the old table becomes 2j (the coordinate zero) and 2j + 1 (one); walk down to keep inputs.
            for (uint256 j = size; j > 0; --j) {
                uint256 v = evals[j - 1];
                uint256 prod = v.eMul(z[i]);
                evals[2 * j - 1] = prod;
                evals[2 * j - 2] = v.eSub(prod);
            }
            size <<= 1;
        }
    }

    /// @notice The multilinear extension of `values`, a table of 2^n evaluations, at `z`, by folding the last
    ///         coordinate first. Consumes `values`.
    function evaluate(uint256[] memory values, uint256[] memory z) internal pure returns (uint256) {
        uint256 n = z.length;
        if (values.length != 1 << n) revert DimensionMismatch();
        uint256 size = values.length;
        for (uint256 k = n; k > 0; --k) {
            uint256 x = z[k - 1];
            size >>= 1;
            for (uint256 j = 0; j < size; ++j) {
                uint256 lo = values[2 * j];
                values[j] = lo.eAdd(x.eMul(values[2 * j + 1].eSub(lo)));
            }
        }
        return values[0];
    }

    /// @notice `evaluate` of `values` taken as a table of 2^n evaluations as `Mle::blocking_eval_at` takes it: the
    ///         table's missing entries zero, and entries past 2^n ignored.
    function evaluatePadded(uint256[] memory values, uint256[] memory z) internal pure returns (uint256) {
        uint256[] memory table = new uint256[](1 << z.length);
        uint256 n = values.length < table.length ? values.length : table.length;
        for (uint256 i = 0; i < n; ++i) {
            table[i] = values[i];
        }
        return evaluate(table, z);
    }

    /// @notice The integer whose big-endian bits are the coordinates of `b`, each 0 or 1, as a field element
    ///         (`Point::bit_string_evaluation`).
    function bitStringEvaluation(uint256[] memory b) internal pure returns (uint256 v) {
        for (uint256 i = 0; i < b.length; ++i) {
            v = KoalaBear.add(KoalaBear.mul(v, 2), b[i]);
        }
    }

    /// @notice `n`'s low `dimension` bits, most significant first (`Point::from_usize`).
    function bitsOf(uint256 n, uint256 dimension) internal pure returns (uint256[] memory b) {
        b = new uint256[](dimension);
        for (uint256 i = 0; i < dimension; ++i) {
            b[i] = (n >> (dimension - 1 - i)) & 1;
        }
    }
}
