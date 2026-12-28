// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IPoseidon2} from "./Challenger.sol";
import {KoalaBear} from "./KoalaBear.sol";
import {MerkleTcs} from "./MerkleTcs.sol";
import {ProofReader} from "./ProofReader.sol";

/// @title BasefoldQueries
/// @notice The query phase of `slop_basefold::BasefoldVerifier::verify_mle_evaluations`, one query at a time: the
///         component polynomials' rows at the query's index, combined by the batching coefficients, then folded
///         through every FRI round, each round's pair of evaluations opened against its tree, to the final
///         polynomial.
/// @notice What a query reads, after the run's terms (`Terms`), which the transcript fixed: for each component
///         round, a 32-bit row width, the row's elements and the row's path, a 16-bit count of siblings and the
///         siblings; then for each FRI round, a 16-bit count of the opened elements, which must be eight, the
///         pair of extension elements' coefficients and the path, counted the same way.
library BasefoldQueries {
    using KoalaBear for uint256;
    using ProofReader for ProofReader.Reader;

    /// @notice What every query of a run checks against, fixed by its transcript.
    struct Terms {
        /// The component rounds' tree roots, their row widths and their trees' height.
        uint256[] componentRoots;
        uint256[] componentWidths;
        uint256 componentLogHeight;
        /// The FRI rounds' tree roots, from the first round, and the log of the blowup.
        uint256[] friRoots;
        uint256 logBlowup;
        /// The FRI rounds' folding challenges, the final polynomial, and the batching coefficient of every
        /// component column in order.
        uint256[] betas;
        uint256 finalPoly;
        uint256[] batchingCoefficients;
    }

    error IncorrectShape();
    error QueryValueMismatch();
    error QueryFinalPolyMismatch();

    /// @notice Checks the query at `index`, reading its openings from `r`.
    function check(IPoseidon2 hasher, Terms memory t, uint256 index, ProofReader.Reader memory r) internal view {
        uint256 folded = _batchEval(hasher, t, index, r);
        uint256 logMaxHeight = t.friRoots.length + t.logBlowup;
        if (logMaxHeight != t.componentLogHeight || logMaxHeight > KoalaBear.TWO_ADICITY) revert IncorrectShape();
        uint256 x = KoalaBear.exp(KoalaBear.twoAdicGenerator(logMaxHeight), _reverseBits(index, logMaxHeight));
        uint256[] memory pair = new uint256[](8);
        for (uint256 round = 0; round < t.friRoots.length; ++round) {
            if (r.u16() != 8) revert IncorrectShape();
            for (uint256 i = 0; i < 8; ++i) {
                pair[i] = r.base();
            }
            folded = _fold(t.betas[round], pair, index, x, folded);
            index >>= 1;
            x = KoalaBear.mul(x, x);
            MerkleTcs.checkRow(hasher, t.friRoots[round], logMaxHeight - 1 - round, index, pair, r.digests(r.u16()));
        }
        if (folded != t.finalPoly) revert QueryFinalPolyMismatch();
    }

    /// @notice One FRI round's fold of the query at `index`, its point `x`: the opened pair of evaluations, `pair`'s
    ///         two extension elements, must hold `folded` at the index's side, and fold to
    ///         `e0 + (beta - xs0)(e1 - e0) / (xs1 - xs0)`, where `xs` is `[x, x]` with the sibling's entry negated.
    function _fold(uint256 beta, uint256[] memory pair, uint256 index, uint256 x, uint256 folded)
        private
        pure
        returns (uint256)
    {
        uint256 e0 = KoalaBear.ext(pair[0], pair[1], pair[2], pair[3]);
        uint256 e1 = KoalaBear.ext(pair[4], pair[5], pair[6], pair[7]);
        if ((index & 1 == 0 ? e0 : e1) != folded) revert QueryValueMismatch();
        uint256 xs0 = index & 1 == 0 ? x : KoalaBear.neg(x);
        uint256 xs1 = index & 1 == 0 ? KoalaBear.neg(x) : x;
        uint256 slope = e1.eSub(e0).eMulBase(KoalaBear.inv(KoalaBear.sub(xs1, xs0)));
        return e0.eAdd(beta.eSubBase(xs0).eMul(slope));
    }

    /// @notice The component rows at `index`, each checked against its tree, combined by the batching
    ///         coefficients.
    function _batchEval(IPoseidon2 hasher, Terms memory t, uint256 index, ProofReader.Reader memory r)
        private
        view
        returns (uint256 batchEval)
    {
        uint256 column;
        for (uint256 round = 0; round < t.componentRoots.length; ++round) {
            uint256 width = r.u32();
            if (width != t.componentWidths[round]) revert IncorrectShape();
            uint256[] memory row = r.bases(width);
            for (uint256 i = 0; i < width; ++i) {
                batchEval = batchEval.eAdd(t.batchingCoefficients[column + i].eMulBase(row[i]));
            }
            column += width;
            MerkleTcs.checkRow(hasher, t.componentRoots[round], t.componentLogHeight, index, row, r.digests(r.u16()));
        }
    }

    /// @notice `index`'s low `bits` bits reversed (`reverse_bits_len`).
    function _reverseBits(uint256 index, uint256 bits) private pure returns (uint256 reversed) {
        for (uint256 i = 0; i < bits; ++i) {
            reversed = (reversed << 1) | ((index >> i) & 1);
        }
    }
}
