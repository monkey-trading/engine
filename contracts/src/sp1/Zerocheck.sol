// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Challenger} from "./Challenger.sol";
import {GkrFinish} from "./GkrFinish.sol";
import {KoalaBear} from "./KoalaBear.sol";
import {Multilinear} from "./Multilinear.sol";
import {Openings} from "./Openings.sol";
import {ProofReader} from "./ProofReader.sol";
import {Sumcheck} from "./Sumcheck.sol";
import {ICompressConstraints} from "./ICompressConstraints.sol";
import {CompressAir} from "./generated/CompressAir.sol";
import {CompressShape} from "./generated/CompressShape.sol";

/// @title Zerocheck
/// @notice `ShardVerifier::verify_zerocheck`: every chip's constraints at the zerocheck's point, net of its padding
///         rows, batched with its opened values and the GKR proof's trace evaluations, against the zerocheck's
///         sumcheck.
/// @notice Layout: the zerocheck's sumcheck proof, then the chips' opened values (`Openings`, the zerocheck
///         layout).
library Zerocheck {
    using KoalaBear for uint256;
    using ProofReader for ProofReader.Reader;
    using Challenger for Challenger.State;

    struct Inputs {
        /// Each chip's height.
        uint256[] heights;
        /// The GKR proof's trace point and the chips' trace evaluations there.
        uint256[] gkrPoint;
        Openings.Chips gkrOpenings;
        /// The proof's public values.
        uint256[] publicValues;
        /// The evaluators of the chips' constraints, as `CompressAir.evaluator` numbers them.
        ICompressConstraints[] evaluators;
    }

    error InvalidShape();
    error InconsistencyWithEval();
    /// @notice `verify_zerocheck`'s check that the sumcheck's claimed sum is the GKR trace evaluations' sum, which SP1
    ///         reports as the sumcheck's `InconsistencyWithClaimedSum`: named apart here from the sumcheck's own check.
    error ZerocheckSumMismatch();

    /// @notice The zerocheck's challenges and what every chip's term shares.
    struct Challenges {
        uint256 alpha;
        uint256 batch;
        uint256 lambda;
        uint256 eq;
        uint256[] extended;
    }

    /// @notice Checks the zerocheck and returns its point and the chips' opened values there.
    function verify(Challenger.State memory c, ProofReader.Reader memory r, Inputs memory input)
        internal
        view
        returns (uint256[] memory point, Openings.Chips memory opened)
    {
        Sumcheck.Proof memory p = Sumcheck.read(r);
        opened = Openings.read(r, false);
        Challenges memory ch;
        ch.alpha = c.sampleExt();
        ch.batch = c.sampleExt();
        ch.lambda = c.sampleExt();
        uint256 rows = CompressShape.MAX_LOG_ROW_COUNT;
        if (input.gkrPoint.length != rows || p.point.length != rows) revert InvalidShape();
        ch.eq = Multilinear.fullLagrangeEval(input.gkrPoint, p.point);
        ch.extended = GkrFinish._withLeadingZero(p.point);
        uint256 rlc;
        for (uint256 i = 0; i < CompressShape.NUM_CHIPS; ++i) {
            rlc = rlc.eMul(ch.lambda).eAdd(_term(i, opened, input, ch));
        }
        if (p.eval != rlc) revert InconsistencyWithEval();
        uint256 modification;
        for (uint256 i = 0; i < CompressShape.NUM_CHIPS; ++i) {
            modification = ch.lambda
                .eMul(modification)
                .eAdd(_powerSum(input.gkrOpenings.main[i], input.gkrOpenings.preprocessed[i], ch.batch));
        }
        if (p.claimedSum != modification) revert ZerocheckSumMismatch();
        Sumcheck.partiallyVerify(p, c, rows, 4);
        Openings.observe(c, opened);
        point = p.point;
    }

    /// @notice Chip `i`'s term of the zerocheck's claim: `eq` times its constraints, net of padding, plus its opened
    ///         values batched.
    function _term(uint256 i, Openings.Chips memory opened, Inputs memory input, Challenges memory ch)
        private
        view
        returns (uint256)
    {
        uint256 geq = Multilinear.fullGeq(Multilinear.bitsOf(input.heights[i], ch.extended.length), ch.extended);
        uint256 constraints = _constraints(i, opened, input, ch.alpha, geq);
        return ch.eq.eMul(constraints.eAdd(_powerSum(opened.main[i], opened.preprocessed[i], ch.batch)));
    }

    /// @notice Chip `i`'s folded constraints at its opened values, less their value on a padding row, all zero,
    ///         times the padding rows' indicator.
    function _constraints(uint256 i, Openings.Chips memory opened, Inputs memory input, uint256 alpha, uint256 geq)
        private
        view
        returns (uint256)
    {
        ICompressConstraints evaluator = input.evaluators[CompressAir.evaluator(i)];
        uint256 atOpening = evaluator.fold(i, opened.main[i], opened.preprocessed[i], input.publicValues, alpha);
        uint256 atPadding = evaluator.fold(
            i,
            new uint256[](opened.main[i].length),
            new uint256[](opened.preprocessed[i].length),
            input.publicValues,
            alpha
        );
        return atOpening.eSub(atPadding.eMul(geq));
    }

    /// @notice Sum of `main` then `preprocessed`, the k-th value times `batch^(k+1)`.
    function _powerSum(uint256[] memory main, uint256[] memory preprocessed, uint256 batch)
        private
        pure
        returns (uint256 sum)
    {
        uint256 power = batch;
        for (uint256 k = 0; k < main.length; ++k) {
            sum = sum.eAdd(main[k].eMul(power));
            power = power.eMul(batch);
        }
        for (uint256 k = 0; k < preprocessed.length; ++k) {
            sum = sum.eAdd(preprocessed[k].eMul(power));
            power = power.eMul(batch);
        }
    }
}
