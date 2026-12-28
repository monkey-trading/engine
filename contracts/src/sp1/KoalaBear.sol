// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

/// @title KoalaBear
/// @notice Arithmetic in SP1 6.10's base field, KoalaBear (p = 2^31 - 2^24 + 1), and in its degree-4 extension
///         F[X] / (X^4 - 3), the field SP1's compressed proof draws its challenges from (`slop_koala_bear`,
///         `BinomialExtensionField<KoalaBear, 4>`).
/// @notice A base element is a word below `P`. An extension element is one word of four 64-bit lanes, the
///         coefficient of X^i in lane i, each below `P`: `c0 | c1 << 64 | c2 << 128 | c3 << 192`. Every function
///         takes canonical elements and returns canonical elements; the readers (`ProofReader`) refuse a
///         non-canonical element from a proof.
library KoalaBear {
    /// @notice The base field's order.
    uint256 internal constant P = 0x7f000001;
    /// @notice The extension's non-residue: X^4 = W.
    uint256 internal constant W = 3;
    /// @notice A generator of the base field's subgroup of order 2^24, its largest power-of-two subgroup
    ///         (`KoalaBear::two_adic_generator(24)`).
    uint256 internal constant TWO_ADIC_GENERATOR = 0x6ac49f88;
    /// @notice The base field's two-adicity.
    uint256 internal constant TWO_ADICITY = 24;
    /// @notice The extension's one.
    uint256 internal constant ONE = 1;

    uint256 private constant LANE = 0xffffffffffffffff;

    error ZeroInverse();

    // ---- The base field ----

    function add(uint256 a, uint256 b) internal pure returns (uint256) {
        return addmod(a, b, P);
    }

    function sub(uint256 a, uint256 b) internal pure returns (uint256) {
        return addmod(a, P - b, P);
    }

    function neg(uint256 a) internal pure returns (uint256) {
        return a == 0 ? 0 : P - a;
    }

    function mul(uint256 a, uint256 b) internal pure returns (uint256) {
        return mulmod(a, b, P);
    }

    /// @notice `a^e`.
    function exp(uint256 a, uint256 e) internal pure returns (uint256 r) {
        assembly ("memory-safe") {
            r := 1
            for {} e {} {
                if and(e, 1) { r := mulmod(r, a, P) }
                a := mulmod(a, a, P)
                e := shr(1, e)
            }
        }
    }

    /// @notice `a^-1`; reverts `ZeroInverse` for zero.
    function inv(uint256 a) internal pure returns (uint256) {
        if (a == 0) revert ZeroInverse();
        return exp(a, P - 2);
    }

    /// @notice A generator of the subgroup of order 2^bits, `bits` at most `TWO_ADICITY`
    ///         (`TwoAdicField::two_adic_generator`).
    function twoAdicGenerator(uint256 bits) internal pure returns (uint256) {
        return exp(TWO_ADIC_GENERATOR, 1 << (TWO_ADICITY - bits));
    }

    // ---- The extension ----

    /// @notice The extension element with coefficients `c0..c3`, each canonical.
    function ext(uint256 c0, uint256 c1, uint256 c2, uint256 c3) internal pure returns (uint256) {
        return c0 | (c1 << 64) | (c2 << 128) | (c3 << 192);
    }

    /// @notice The coefficient of X^i.
    function coeff(uint256 e, uint256 i) internal pure returns (uint256) {
        return (e >> (64 * i)) & LANE;
    }

    function eAdd(uint256 a, uint256 b) internal pure returns (uint256 r) {
        assembly ("memory-safe") {
            r := addmod(and(a, LANE), and(b, LANE), P)
            r := or(r, shl(64, addmod(and(shr(64, a), LANE), and(shr(64, b), LANE), P)))
            r := or(r, shl(128, addmod(and(shr(128, a), LANE), and(shr(128, b), LANE), P)))
            r := or(r, shl(192, addmod(shr(192, a), shr(192, b), P)))
        }
    }

    function eSub(uint256 a, uint256 b) internal pure returns (uint256 r) {
        assembly ("memory-safe") {
            r := addmod(and(a, LANE), sub(P, and(b, LANE)), P)
            r := or(r, shl(64, addmod(and(shr(64, a), LANE), sub(P, and(shr(64, b), LANE)), P)))
            r := or(r, shl(128, addmod(and(shr(128, a), LANE), sub(P, and(shr(128, b), LANE)), P)))
            r := or(r, shl(192, addmod(shr(192, a), sub(P, shr(192, b)), P)))
        }
    }

    function eNeg(uint256 a) internal pure returns (uint256) {
        return eSub(0, a);
    }

    /// @notice `a * b` in the extension: the product of the two polynomials reduced by X^4 = 3.
    function eMul(uint256 a, uint256 b) internal pure returns (uint256 r) {
        assembly ("memory-safe") {
            let a0 := and(a, LANE)
            let a1 := and(shr(64, a), LANE)
            let a2 := and(shr(128, a), LANE)
            let a3 := shr(192, a)
            let b0 := and(b, LANE)
            let b1 := and(shr(64, b), LANE)
            let b2 := and(shr(128, b), LANE)
            let b3 := shr(192, b)
            // Each product is below 2^62, so every sum below fits a word before its one reduction.
            r := mod(add(mul(a0, b0), mul(W, add(add(mul(a1, b3), mul(a2, b2)), mul(a3, b1)))), P)
            r := or(r, shl(64, mod(add(add(mul(a0, b1), mul(a1, b0)), mul(W, add(mul(a2, b3), mul(a3, b2)))), P)))
            r := or(r, shl(128, mod(add(add(add(mul(a0, b2), mul(a1, b1)), mul(a2, b0)), mul(W, mul(a3, b3))), P)))
            r := or(r, shl(192, mod(add(add(mul(a0, b3), mul(a1, b2)), add(mul(a2, b1), mul(a3, b0))), P)))
        }
    }

    function eSquare(uint256 a) internal pure returns (uint256) {
        return eMul(a, a);
    }

    /// @notice `a * b` for a base element `b`.
    function eMulBase(uint256 a, uint256 b) internal pure returns (uint256 r) {
        assembly ("memory-safe") {
            r := mulmod(and(a, LANE), b, P)
            r := or(r, shl(64, mulmod(and(shr(64, a), LANE), b, P)))
            r := or(r, shl(128, mulmod(and(shr(128, a), LANE), b, P)))
            r := or(r, shl(192, mulmod(shr(192, a), b, P)))
        }
    }

    /// @notice `a + b` for a base element `b`.
    function eAddBase(uint256 a, uint256 b) internal pure returns (uint256) {
        return (a & ~LANE) | addmod(a & LANE, b, P);
    }

    /// @notice `a - b` for a base element `b`.
    function eSubBase(uint256 a, uint256 b) internal pure returns (uint256) {
        return (a & ~LANE) | addmod(a & LANE, P - b, P);
    }

    /// @notice `b - a` for a base element `b`.
    function baseSubE(uint256 b, uint256 a) internal pure returns (uint256) {
        return eAddBase(eNeg(a), b);
    }

    /// @notice `a^-1` in the extension; reverts `ZeroInverse` for zero. With Y = X^2, Y^2 = 3, write
    ///         `a = A + X B` for A, B in F[Y]: then `a (A - X B) = A^2 - Y B^2 = n` lies in F[Y], and
    ///         `a^-1 = (A - X B) n^-1`, with `n^-1 = (n0 - n1 Y) / (n0^2 - 3 n1^2)`.
    function eInv(uint256 a) internal pure returns (uint256) {
        if (a == 0) revert ZeroInverse();
        uint256 a0 = a & LANE;
        uint256 a1 = (a >> 64) & LANE;
        uint256 a2 = (a >> 128) & LANE;
        uint256 a3 = a >> 192;
        // A = a0 + a2 Y, B = a1 + a3 Y; A^2 = a0^2 + 3 a2^2 + 2 a0 a2 Y; Y B^2 = 3 (2 a1 a3) + (a1^2 + 3 a3^2) Y.
        uint256 n0 = addmod(
            addmod(mulmod(a0, a0, P), mulmod(W, mulmod(a2, a2, P), P), P),
            P - mulmod(W, mulmod(2, mulmod(a1, a3, P), P), P),
            P
        );
        uint256 n1 = addmod(
            mulmod(2, mulmod(a0, a2, P), P), P - addmod(mulmod(a1, a1, P), mulmod(W, mulmod(a3, a3, P), P), P), P
        );
        uint256 d = inv(addmod(mulmod(n0, n0, P), P - mulmod(W, mulmod(n1, n1, P), P), P));
        // n^-1 = m0 + m1 Y.
        uint256 m0 = mulmod(n0, d, P);
        uint256 m1 = mulmod(P - n1, d, P);
        // (A - X B)(m0 + m1 Y): coefficients of 1, X, X^2, X^3 with X^2 = Y and Y^2 = 3.
        uint256 c0 = addmod(mulmod(a0, m0, P), mulmod(W, mulmod(a2, m1, P), P), P);
        uint256 c2 = addmod(mulmod(a0, m1, P), mulmod(a2, m0, P), P);
        uint256 c1 = P - addmod(mulmod(a1, m0, P), mulmod(W, mulmod(a3, m1, P), P), P);
        uint256 c3 = P - addmod(mulmod(a1, m1, P), mulmod(a3, m0, P), P);
        return ext(c0, c1 == P ? 0 : c1, c2, c3 == P ? 0 : c3);
    }

    /// @notice `a / b` in the extension.
    function eDiv(uint256 a, uint256 b) internal pure returns (uint256) {
        return eMul(a, eInv(b));
    }

    /// @notice `1 - a`.
    function eOneMinus(uint256 a) internal pure returns (uint256) {
        return eAddBase(eNeg(a), 1);
    }
}
