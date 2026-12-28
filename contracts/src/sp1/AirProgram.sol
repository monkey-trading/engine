// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {KoalaBear} from "./KoalaBear.sol";

/// @title AirProgram
/// @notice Runs the programs `contracts/sp1-vectors` generates from SP1's own chips (`generated/CompressAir.sol`):
///         a chip's constraints folded by a challenge, as `VerifierConstraintFolder` folds them, and a chip's
///         interactions evaluated, as `Interaction::eval` evaluates them.
/// @notice A constraint program's register file starts as the main columns, the preprocessed columns, the public
///         values and the program's constants. Each operation is a byte, then for `ADD`, `SUB` and `MUL` a 16-bit
///         result register and two operand registers, for `NEG` a result and one operand, and for `ACC` one operand,
///         which it folds into the accumulator: `accumulator * alpha + x`.
library AirProgram {
    using KoalaBear for uint256;

    uint256 internal constant ADD = 1;
    uint256 internal constant SUB = 2;
    uint256 internal constant MUL = 3;
    uint256 internal constant NEG = 4;
    uint256 internal constant ACC = 5;

    error ProgramShape();

    /// @notice The chip's constraints at the opened row (`main`, `preprocessed`), folded by `alpha`.
    /// @param constants The program's constants, four big-endian bytes each.
    function fold(
        bytes memory code,
        bytes memory constants,
        uint256 registers,
        uint256[] memory main,
        uint256[] memory preprocessed,
        uint256[] memory publicValues,
        uint256 alpha
    ) internal pure returns (uint256) {
        uint256[] memory reg = new uint256[](registers);
        uint256 k = _copy(reg, 0, main);
        k = _copy(reg, k, preprocessed);
        k = _copy(reg, k, publicValues);
        for (uint256 i = 0; i < constants.length; i += 4) {
            reg[k++] = _u32(constants, i);
        }
        return _run(code, reg, alpha);
    }

    function _copy(uint256[] memory reg, uint256 k, uint256[] memory values) private pure returns (uint256) {
        for (uint256 i = 0; i < values.length; ++i) {
            reg[k++] = values[i];
        }
        return k;
    }

    /// @notice Runs `code` over the register file `reg`, returning the accumulator. Reverts `ProgramShape` on an
    ///         unknown operation, a register past the file, or code that ends inside an operation.
    function _run(bytes memory code, uint256[] memory reg, uint256 alpha) private pure returns (uint256 acc) {
        bool bad;
        assembly ("memory-safe") {
            function eadd(a, b) -> r {
                let P := 0x7f000001
                let L := 0xffffffffffffffff
                r := addmod(and(a, L), and(b, L), P)
                r := or(r, shl(64, addmod(and(shr(64, a), L), and(shr(64, b), L), P)))
                r := or(r, shl(128, addmod(and(shr(128, a), L), and(shr(128, b), L), P)))
                r := or(r, shl(192, addmod(shr(192, a), shr(192, b), P)))
            }
            function esub(a, b) -> r {
                let P := 0x7f000001
                let L := 0xffffffffffffffff
                r := addmod(and(a, L), sub(P, and(b, L)), P)
                r := or(r, shl(64, addmod(and(shr(64, a), L), sub(P, and(shr(64, b), L)), P)))
                r := or(r, shl(128, addmod(and(shr(128, a), L), sub(P, and(shr(128, b), L)), P)))
                r := or(r, shl(192, addmod(shr(192, a), sub(P, shr(192, b)), P)))
            }
            function emul(a, b) -> r {
                let P := 0x7f000001
                let L := 0xffffffffffffffff
                let a0 := and(a, L)
                let a1 := and(shr(64, a), L)
                let a2 := and(shr(128, a), L)
                let a3 := shr(192, a)
                let b0 := and(b, L)
                let b1 := and(shr(64, b), L)
                let b2 := and(shr(128, b), L)
                let b3 := shr(192, b)
                r := mod(add(mul(a0, b0), mul(3, add(add(mul(a1, b3), mul(a2, b2)), mul(a3, b1)))), P)
                r := or(r, shl(64, mod(add(add(mul(a0, b1), mul(a1, b0)), mul(3, add(mul(a2, b3), mul(a3, b2)))), P)))
                r := or(r, shl(128, mod(add(add(add(mul(a0, b2), mul(a1, b1)), mul(a2, b0)), mul(3, mul(a3, b3))), P)))
                r := or(r, shl(192, mod(add(add(mul(a0, b3), mul(a1, b2)), add(mul(a2, b1), mul(a3, b0))), P)))
            }
            let n := mload(reg)
            let base := add(reg, 32)
            let cursor := add(code, 32)
            let end := add(cursor, mload(code))
            for {} lt(cursor, end) {} {
                let w := mload(cursor)
                let op := shr(248, w)
                let first := and(shr(232, w), 0xffff)
                switch op
                case 5 {
                    bad := or(bad, iszero(lt(first, n)))
                    acc := eadd(emul(acc, alpha), mload(add(base, mul(32, first))))
                    cursor := add(cursor, 3)
                }
                case 4 {
                    let a := and(shr(216, w), 0xffff)
                    bad := or(bad, or(iszero(lt(first, n)), iszero(lt(a, n))))
                    if iszero(bad) {
                        mstore(add(base, mul(32, first)), esub(0, mload(add(base, mul(32, a)))))
                    }
                    cursor := add(cursor, 5)
                }
                default {
                    let a := and(shr(216, w), 0xffff)
                    let b := and(shr(200, w), 0xffff)
                    bad := or(bad, or(iszero(lt(first, n)), or(iszero(lt(a, n)), iszero(lt(b, n)))))
                    let x := mload(add(base, mul(32, a)))
                    let y := mload(add(base, mul(32, b)))
                    let r
                    switch op
                    case 1 { r := eadd(x, y) }
                    case 2 { r := esub(x, y) }
                    case 3 { r := emul(x, y) }
                    default { bad := 1 }
                    // A bad index writes nowhere: the run reverts once it ends.
                    if iszero(bad) { mstore(add(base, mul(32, first)), r) }
                    cursor := add(cursor, 7)
                }
                if bad { break }
            }
            bad := or(bad, iszero(eq(cursor, end)))
        }
        if (bad) revert ProgramShape();
    }

    function _u16(bytes memory code, uint256 at_) private pure returns (uint256 v) {
        assembly ("memory-safe") {
            v := shr(240, mload(add(add(code, 32), at_)))
        }
    }

    function _u32(bytes memory code, uint256 at_) private pure returns (uint256 v) {
        assembly ("memory-safe") {
            v := shr(224, mload(add(add(code, 32), at_)))
        }
    }

    /// @notice A virtual column at `columns` (main then preprocessed), and at the zero row: the constant plus
    ///         each term's column times its weight. Returns where the next field starts.
    function _virtual(bytes memory code, uint256 pc, uint256[] memory columns)
        private
        pure
        returns (uint256 value, uint256 zero, uint256 next)
    {
        zero = _u32(code, pc);
        value = zero;
        uint256 terms = uint8(code[pc + 4]);
        pc += 5;
        for (uint256 t = 0; t < terms; ++t) {
            value = value.eAdd(columns[_u16(code, pc)].eMulBase(_u32(code, pc + 2)));
            pc += 6;
        }
        next = pc;
    }

    /// @notice What `interactions` evaluates a chip's interactions with, and where it writes them.
    struct Interactions {
        /// The chip's interactions program.
        bytes code;
        /// The chip's main evaluations, then its preprocessed ones.
        uint256[] columns;
        uint256 alpha;
        /// The fingerprint's coefficients, `partial_lagrange(beta_seed)`.
        uint256[] betas;
        /// The indicator of the chip's padding rows at the point.
        uint256 geq;
        uint256[] numerators;
        uint256[] denominators;
    }

    /// @notice Each interaction's numerator and denominator at the trace point, net of the padding rows past the
    ///         chip's height (`verify_logup_gkr`): `real - padding * geq` and `real + (1 - padding) * geq`, a
    ///         receive's numerator negated. Writes them from `at_` in `numerators` and `denominators` and returns
    ///         the next index.
    function interactions(Interactions memory x, uint256 at_) internal pure returns (uint256) {
        uint256 count = uint8(x.code[0]);
        uint256 pc = 1;
        for (uint256 i = 0; i < count; ++i) {
            bool isSend = x.code[pc] != 0;
            uint256 numerator;
            uint256 denominator;
            (numerator, denominator, pc) = _interaction(x, pc + 1);
            x.numerators[at_] = isSend ? numerator : numerator.eNeg();
            x.denominators[at_] = denominator;
            ++at_;
        }
        if (pc != x.code.length) revert ProgramShape();
        return at_;
    }

    /// @notice The interaction whose argument index is at `pc`: its numerator and denominator net of padding, and
    ///         where the next interaction starts.
    function _interaction(Interactions memory x, uint256 pc)
        private
        pure
        returns (uint256 numerator, uint256 denominator, uint256 next)
    {
        uint256 fingerprint = x.alpha.eAdd(x.betas[0].eMulBase(uint8(x.code[pc])));
        uint256 multiplicity;
        uint256 padMultiplicity;
        (multiplicity, padMultiplicity, pc) = _virtual(x.code, pc + 1, x.columns);
        uint256 padFingerprint;
        (fingerprint, padFingerprint, next) = _values(x, pc, fingerprint);
        numerator = multiplicity.eSub(x.geq.eMulBase(padMultiplicity));
        denominator = fingerprint.eAdd(padFingerprint.eOneMinus().eMul(x.geq));
    }

    /// @notice The fingerprint with the interaction's values at `pc` added, at the opening and at a padding row.
    function _values(Interactions memory x, uint256 pc, uint256 fingerprint)
        private
        pure
        returns (uint256 real, uint256 padding, uint256 next)
    {
        uint256 values = uint8(x.code[pc]);
        pc += 1;
        (real, padding) = (fingerprint, fingerprint);
        for (uint256 v = 0; v < values; ++v) {
            uint256 value;
            uint256 padValue;
            (value, padValue, pc) = _virtual(x.code, pc, x.columns);
            real = real.eAdd(value.eMul(x.betas[v + 1]));
            padding = padding.eAdd(x.betas[v + 1].eMulBase(padValue));
        }
        next = pc;
    }
}
