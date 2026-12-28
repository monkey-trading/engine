// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Challenger} from "./Challenger.sol";
import {KoalaBear} from "./KoalaBear.sol";
import {Multilinear} from "./Multilinear.sol";
import {ProofReader} from "./ProofReader.sol";
import {Sumcheck} from "./Sumcheck.sol";

/// @title LogupGkr
/// @notice `sp1_hypercube::LogUpGkrVerifier::verify_logup_gkr` up to the trace's evaluations: the proof of work,
///         the challenges, the circuit's output, its cumulative sum, and each layer's sumcheck down to the claim on
///         the trace. `InteractionCheck` checks that claim against the chips' interactions.
/// @notice SP1's recursion machine sends no interaction through its public values
///         (`ExecutionRecord::eval_public_values` is empty), so the output's cumulative sum must be zero.
library LogupGkr {
    using KoalaBear for uint256;
    using ProofReader for ProofReader.Reader;
    using Challenger for Challenger.State;

    /// @notice The bits of proof of work before the challenges (`GKR_GRINDING_BITS`).
    uint256 internal constant GRINDING_BITS = 12;

    /// @notice Where the layers have reached: the point of the current claim and the claim's numerator and
    ///         denominator evaluations.
    struct Claim {
        uint256[] point;
        uint256 numerator;
        uint256 denominator;
    }

    error Pow();
    error InvalidShape();
    error ZeroDenominator();
    error CumulativeSumMismatch();
    error InconsistentSumcheckClaim(uint256 round);
    error InconsistentEvaluation(uint256 round);

    /// @notice Reads the proof-of-work witness and the circuit's output, samples the challenges and the first
    ///         point, and returns the challenges and the first claim. Layout: the witness; a 32-bit count of the
    ///         numerator's evaluations and them; the denominator's likewise.
    /// @param interactionVariables The log of the interaction count rounded up to a power of two.
    /// @param betaSeedDimension The dimension of the fingerprint's seed point.
    function start(
        Challenger.State memory c,
        ProofReader.Reader memory r,
        uint256 interactionVariables,
        uint256 betaSeedDimension
    ) internal view returns (uint256 alpha, uint256[] memory betaSeed, Claim memory claim) {
        if (!c.checkWitness(GRINDING_BITS, r.base())) revert Pow();
        alpha = c.sampleExt();
        betaSeed = c.samplePoint(betaSeedDimension);
        // The public values' challenge, which the recursion machine's empty public-value interactions never use.
        c.sampleExt();
        uint256 size = 1 << (interactionVariables + 1);
        uint256[] memory numerator = r.exts(r.u32());
        uint256[] memory denominator = r.exts(r.u32());
        if (numerator.length != size || denominator.length != size) revert InvalidShape();
        _observeVariable(c, numerator);
        _observeVariable(c, denominator);
        uint256 sum;
        for (uint256 i = 0; i < size; ++i) {
            if (denominator[i] == 0) revert ZeroDenominator();
        }
        for (uint256 i = 0; i < size; ++i) {
            sum = sum.eAdd(numerator[i].eDiv(denominator[i]));
        }
        if (sum != 0) revert CumulativeSumMismatch();
        claim.point = c.samplePoint(interactionVariables + 1);
        claim.numerator = Multilinear.evaluate(numerator, claim.point);
        claim.denominator = Multilinear.evaluate(denominator, claim.point);
    }

    /// @notice Reads and checks layer `round` from `r`, moving `claim` to the next layer. Layout: the four
    ///         evaluations (numerator 0 and 1, denominator 0 and 1), then the layer's sumcheck proof.
    function round(
        Challenger.State memory c,
        ProofReader.Reader memory r,
        uint256 roundIndex,
        uint256 interactionVariables,
        Claim memory claim
    ) internal view {
        uint256 n0 = r.ext();
        uint256 n1 = r.ext();
        uint256 d0 = r.ext();
        uint256 d1 = r.ext();
        Sumcheck.Proof memory p = Sumcheck.read(r);
        uint256 lambda = c.sampleExt();
        if (p.claimedSum != claim.numerator.eMul(lambda).eAdd(claim.denominator)) {
            revert InconsistentSumcheckClaim(roundIndex);
        }
        Sumcheck.partiallyVerify(p, c, roundIndex + interactionVariables + 1, 3);
        uint256 eqEval = Multilinear.fullLagrangeEval(p.point, claim.point);
        uint256 numeratorSumcheck = n0.eMul(d1).eAdd(n1.eMul(d0));
        uint256 denominatorSumcheck = d0.eMul(d1);
        if (p.eval != eqEval.eMul(numeratorSumcheck.eMul(lambda).eAdd(denominatorSumcheck))) {
            revert InconsistentEvaluation(roundIndex);
        }
        c.observeExt(n0);
        c.observeExt(n1);
        c.observeExt(d0);
        c.observeExt(d1);
        uint256 last = c.sampleExt();
        uint256 dimension = p.point.length;
        claim.point = new uint256[](dimension + 1);
        for (uint256 i = 0; i < dimension; ++i) {
            claim.point[i] = p.point[i];
        }
        claim.point[dimension] = last;
        claim.numerator = n0.eAdd(n1.eSub(n0).eMul(last));
        claim.denominator = d0.eAdd(d1.eSub(d0).eMul(last));
    }

    function _observeVariable(Challenger.State memory c, uint256[] memory es) private view {
        c.observe(es.length);
        for (uint256 i = 0; i < es.length; ++i) {
            c.observeExt(es[i]);
        }
    }
}
