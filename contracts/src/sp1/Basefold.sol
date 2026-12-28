// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {BasefoldQueries} from "./BasefoldQueries.sol";
import {Challenger, IPoseidon2} from "./Challenger.sol";
import {KoalaBear} from "./KoalaBear.sol";
import {MerkleTcs} from "./MerkleTcs.sol";
import {Multilinear} from "./Multilinear.sol";
import {ProofReader} from "./ProofReader.sol";

/// @title Basefold
/// @notice The dense commitment's check up to its queries: `slop_stacked::StackedPcsVerifier`'s stacking check
///         and `slop_basefold::BasefoldVerifier::verify_mle_evaluations`'s batching, folding rounds, proofs of
///         work and query sampling, with each tree's commitment checked once for every query (`BasefoldQueries`
///         checks the queries).
/// @notice Layout: a 16-bit count of rounds and each round's batch evaluations, a 32-bit count and them; the
///         batch grinding witness; a 16-bit count of univariate messages and each message's two coefficients; a
///         16-bit count of FRI commitments and them; the final polynomial; the proof-of-work witness; then a 16-bit
///         count of component rounds and a 16-bit count of FRI rounds, and for each such round its tree's root,
///         32-bit log height, 32-bit width, and 32-bit counts of opened rows and of paths.
library Basefold {
    using KoalaBear for uint256;
    using ProofReader for ProofReader.Reader;
    using Challenger for Challenger.State;

    /// @notice The bits of proof of work before the batching point (`BATCH_GRINDING_BITS`).
    uint256 internal constant BATCH_GRINDING_BITS = 5;

    struct Params {
        uint256 logStackingHeight;
        uint256 logBlowup;
        uint256 numQueries;
        uint256 powBits;
    }

    error IncorrectShape();
    error StackingError();
    error BatchPow();
    error Pow();
    error SumcheckMismatch();
    error SumcheckFinalPolyMismatch();
    error TwoAdicityOverflow();

    /// @notice Observes the evaluation claim and checks everything up to the queries, returning their terms and
    ///         their indices.
    /// @param commitments The original commitments of the preprocessed and the main trace.
    /// @param totalAreas Each round's area with its padding.
    /// @param point The point of the evaluation claim, its last `logStackingHeight` coordinates the stack's.
    function transcript(
        IPoseidon2 hasher,
        Challenger.State memory c,
        ProofReader.Reader memory r,
        Params memory params,
        uint256[] memory commitments,
        uint256[] memory totalAreas,
        uint256[] memory point,
        uint256 evaluationClaim
    ) internal view returns (BasefoldQueries.Terms memory t, uint256[] memory indices) {
        c.observeExt(evaluationClaim);
        uint256[][] memory batches = new uint256[][](r.u16());
        for (uint256 i = 0; i < batches.length; ++i) {
            batches[i] = r.exts(r.u32());
        }
        uint256[] memory friCommitments =
            _foldStack(c, r, t, _stack(params, batches, commitments, totalAreas, point, evaluationClaim), batches);
        indices = _sampleQueries(c, r, params, t.betas.length);
        _trees(hasher, r, params, t, commitments, batches, friCommitments);
    }

    /// @notice Batches the claims and checks the folding rounds along the stack's point, keeping the challenges and
    ///         the final polynomial in `t`; returns the FRI rounds' commitments.
    function _foldStack(
        Challenger.State memory c,
        ProofReader.Reader memory r,
        BasefoldQueries.Terms memory t,
        uint256[] memory stackPoint,
        uint256[][] memory batches
    ) private view returns (uint256[] memory friCommitments) {
        uint256 claim = _batch(c, r, batches, t);
        (t.betas, t.finalPoly, friCommitments) = _fold(c, r, stackPoint, claim);
    }

    /// @notice Checks the proof of work and samples the queries' indices, each of the log of the largest tree's
    ///         height in bits.
    function _sampleQueries(
        Challenger.State memory c,
        ProofReader.Reader memory r,
        Params memory params,
        uint256 logLen
    ) private view returns (uint256[] memory indices) {
        if (!c.checkWitness(params.powBits, r.base())) revert Pow();
        if (logLen + params.logBlowup > KoalaBear.TWO_ADICITY) revert TwoAdicityOverflow();
        indices = new uint256[](params.numQueries);
        for (uint256 i = 0; i < params.numQueries; ++i) {
            indices[i] = c.sampleBits(logLen + params.logBlowup);
        }
    }

    /// @notice Reads every tree's root and shape, checks each against its commitment, and keeps the roots in `t`.
    function _trees(
        IPoseidon2 hasher,
        ProofReader.Reader memory r,
        Params memory params,
        BasefoldQueries.Terms memory t,
        uint256[] memory commitments,
        uint256[][] memory batches,
        uint256[] memory friCommitments
    ) private view {
        uint256 logLen = t.betas.length;
        uint256 logMaxHeight = logLen + params.logBlowup;
        t.logBlowup = params.logBlowup;
        t.componentLogHeight = logMaxHeight;
        if (r.u16() != commitments.length) revert IncorrectShape();
        if (r.u16() != logLen) revert IncorrectShape();
        t.componentRoots = new uint256[](commitments.length);
        t.componentWidths = new uint256[](commitments.length);
        for (uint256 i = 0; i < commitments.length; ++i) {
            t.componentWidths[i] = batches[i].length;
            t.componentRoots[i] =
                _treeRoot(hasher, r, commitments[i], logMaxHeight, batches[i].length, params.numQueries);
        }
        // FRI round i's tree holds pairs of extension elements, eight elements a row, under 2^(logMaxHeight-1-i).
        t.friRoots = new uint256[](logLen);
        for (uint256 i = 0; i < logLen; ++i) {
            t.friRoots[i] = _treeRoot(hasher, r, friCommitments[i], logMaxHeight - 1 - i, 8, params.numQueries);
        }
    }

    /// @notice The stacking check: each round's area is a whole number of stacks, one batch evaluation a stack,
    ///         and the batch evaluations at the point's first coordinates give the claim. Returns the stack's
    ///         coordinates, the point's last.
    function _stack(
        Params memory params,
        uint256[][] memory batches,
        uint256[] memory commitments,
        uint256[] memory totalAreas,
        uint256[] memory point,
        uint256 evaluationClaim
    ) private pure returns (uint256[] memory stackPoint) {
        uint256 h = params.logStackingHeight;
        if (point.length < h) revert IncorrectShape();
        uint256 batchDimension = point.length - h;
        if (batches.length != totalAreas.length || commitments.length != totalAreas.length) revert IncorrectShape();
        uint256 count;
        for (uint256 i = 0; i < batches.length; ++i) {
            if (totalAreas[i] % (1 << h) != 0 || totalAreas[i] >> h != batches[i].length) revert IncorrectShape();
            count += batches[i].length;
        }
        uint256[] memory flat = new uint256[](count);
        uint256[] memory batchPoint = new uint256[](batchDimension);
        stackPoint = new uint256[](h);
        uint256 k;
        for (uint256 i = 0; i < batches.length; ++i) {
            for (uint256 j = 0; j < batches[i].length; ++j) {
                flat[k++] = batches[i][j];
            }
        }
        for (uint256 i = 0; i < batchDimension; ++i) {
            batchPoint[i] = point[i];
        }
        for (uint256 i = 0; i < h; ++i) {
            stackPoint[i] = point[batchDimension + i];
        }
        if (Multilinear.evaluatePadded(flat, batchPoint) != evaluationClaim) revert StackingError();
    }

    /// @notice Observes the batch evaluations, checks the batch grinding, samples the batching point, and returns
    ///         the claims combined by its coefficients, which it keeps in `t`.
    function _batch(
        Challenger.State memory c,
        ProofReader.Reader memory r,
        uint256[][] memory batches,
        BasefoldQueries.Terms memory t
    ) private view returns (uint256 evalClaim) {
        uint256 total;
        for (uint256 i = 0; i < batches.length; ++i) {
            for (uint256 j = 0; j < batches[i].length; ++j) {
                c.observeExt(batches[i][j]);
            }
            total += batches[i].length;
        }
        if (!c.checkWitness(BATCH_GRINDING_BITS, r.base())) revert BatchPow();
        t.batchingCoefficients = Multilinear.partialLagrange(c.samplePoint(_log2Ceil(total)));
        uint256 k;
        for (uint256 i = 0; i < batches.length; ++i) {
            for (uint256 j = 0; j < batches[i].length; ++j) {
                evalClaim = evalClaim.eAdd(batches[i][j].eMul(t.batchingCoefficients[k++]));
            }
        }
    }

    /// @notice The folding rounds: each round's univariate message and commitment observed, its challenge
    ///         sampled, and the messages checked against the claim along the stack's point, last coordinate first.
    function _fold(Challenger.State memory c, ProofReader.Reader memory r, uint256[] memory stackPoint, uint256 claim)
        private
        view
        returns (uint256[] memory betas, uint256 finalPoly, uint256[] memory commitments)
    {
        uint256 n = r.u16();
        uint256[2][] memory messages = new uint256[2][](n);
        for (uint256 i = 0; i < n; ++i) {
            messages[i][0] = r.ext();
            messages[i][1] = r.ext();
        }
        commitments = r.digests(r.u16());
        if (commitments.length != n || n != stackPoint.length || n == 0) revert IncorrectShape();
        c.observe(n);
        betas = new uint256[](n);
        for (uint256 i = 0; i < n; ++i) {
            c.observeExt(messages[i][0]);
            c.observeExt(messages[i][1]);
            c.observeDigest(commitments[i]);
            betas[i] = c.sampleExt();
        }
        // With the point reversed, round i reads coordinate n - 1 - i.
        uint256 expected = claim;
        for (uint256 i = 0; i < n; ++i) {
            uint256 x = stackPoint[n - 1 - i];
            if (expected != x.eOneMinus().eMul(messages[i][0]).eAdd(x.eMul(messages[i][1]))) revert SumcheckMismatch();
            expected = messages[i][0].eAdd(betas[i].eMul(messages[i][1]));
        }
        finalPoly = r.ext();
        c.observeExt(finalPoly);
        if (finalPoly != expected) revert SumcheckFinalPolyMismatch();
    }

    /// @notice Reads a tree's root and shape, checks the commitment binds them, and returns the root.
    function _treeRoot(
        IPoseidon2 hasher,
        ProofReader.Reader memory r,
        uint256 commitment,
        uint256 logHeight,
        uint256 width,
        uint256 rows
    ) private view returns (uint256 root) {
        root = r.digest();
        uint256 provenHeight = r.u32();
        uint256 provenWidth = r.u32();
        // The opened values' rows and the paths' rows, one each for every query.
        if (provenWidth != width || provenHeight != logHeight || r.u32() != rows || r.u32() != rows) {
            revert IncorrectShape();
        }
        MerkleTcs.checkCommitment(hasher, commitment, root, logHeight, width);
    }

    function _log2Ceil(uint256 n) private pure returns (uint256 k) {
        while ((1 << k) < n) {
            ++k;
        }
    }
}
