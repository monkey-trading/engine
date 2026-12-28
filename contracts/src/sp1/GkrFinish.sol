// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {AirProgram} from "./AirProgram.sol";
import {Challenger} from "./Challenger.sol";
import {KoalaBear} from "./KoalaBear.sol";
import {LogupGkr} from "./LogupGkr.sol";
import {Multilinear} from "./Multilinear.sol";
import {Openings} from "./Openings.sol";
import {ProofReader} from "./ProofReader.sol";
import {CompressAir} from "./generated/CompressAir.sol";
import {CompressShape} from "./generated/CompressShape.sol";

/// @title GkrFinish
/// @notice The end of `verify_logup_gkr`: the last layer's claim, split into its interaction and trace coordinates,
///         checked against every chip's interactions evaluated at the trace evaluations the proof gives, each net of
///         its chip's padding rows.
/// @notice Layout: a 16-bit dimension and the trace point, then the chips' trace evaluations (`Openings`, the GKR
///         layout).
library GkrFinish {
    using KoalaBear for uint256;
    using ProofReader for ProofReader.Reader;

    error InvalidLastLayerDimension();
    error TracePointMismatch();
    error NumeratorEvaluationMismatch();
    error DenominatorEvaluationMismatch();

    /// @notice Checks the claim and returns the trace point and the chips' trace evaluations.
    /// @param heights Each chip's height.
    function finish(
        Challenger.State memory c,
        ProofReader.Reader memory r,
        LogupGkr.Claim memory claim,
        uint256 alpha,
        uint256[] memory betaSeed,
        uint256[] memory heights
    ) internal view returns (uint256[] memory tracePoint, Openings.Chips memory openings) {
        uint256 iv = CompressShape.INTERACTION_VARIABLES;
        if (claim.point.length < iv || claim.point.length - iv != CompressShape.MAX_LOG_ROW_COUNT) {
            revert InvalidLastLayerDimension();
        }
        uint256[] memory interactionPoint = new uint256[](iv);
        tracePoint = new uint256[](claim.point.length - iv);
        for (uint256 i = 0; i < claim.point.length; ++i) {
            if (i < iv) interactionPoint[i] = claim.point[i];
            else tracePoint[i - iv] = claim.point[i];
        }
        uint256[] memory given = r.exts(r.u16());
        if (keccak256(abi.encode(given)) != keccak256(abi.encode(tracePoint))) revert TracePointMismatch();
        openings = Openings.read(r, true);
        Openings.observe(c, openings);
        AirProgram.Interactions memory x;
        x.alpha = alpha;
        x.betas = Multilinear.partialLagrange(betaSeed);
        uint256[] memory extended = _withLeadingZero(tracePoint);
        uint256 size = 1 << iv;
        x.numerators = new uint256[](size);
        x.denominators = new uint256[](size);
        uint256 at_;
        for (uint256 i = 0; i < CompressShape.NUM_CHIPS; ++i) {
            x.code = CompressAir.interactions(i);
            x.columns = _concat(openings.main[i], openings.preprocessed[i]);
            x.geq = Multilinear.fullGeq(Multilinear.bitsOf(heights[i], extended.length), extended);
            at_ = AirProgram.interactions(x, at_);
        }
        for (uint256 i = at_; i < size; ++i) {
            x.denominators[i] = KoalaBear.ONE;
        }
        if (Multilinear.evaluate(x.numerators, interactionPoint) != claim.numerator) {
            revert NumeratorEvaluationMismatch();
        }
        if (Multilinear.evaluate(x.denominators, interactionPoint) != claim.denominator) {
            revert DenominatorEvaluationMismatch();
        }
    }

    /// @notice `point` with a zero coordinate in front (`Point::add_dimension`).
    function _withLeadingZero(uint256[] memory point) internal pure returns (uint256[] memory out) {
        out = new uint256[](point.length + 1);
        for (uint256 i = 0; i < point.length; ++i) {
            out[i + 1] = point[i];
        }
    }

    function _concat(uint256[] memory a, uint256[] memory b) internal pure returns (uint256[] memory out) {
        out = new uint256[](a.length + b.length);
        for (uint256 i = 0; i < a.length; ++i) {
            out[i] = a[i];
        }
        for (uint256 i = 0; i < b.length; ++i) {
            out[a.length + i] = b[i];
        }
    }
}
