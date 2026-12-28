// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Challenger} from "./Challenger.sol";
import {KoalaBear} from "./KoalaBear.sol";
import {ProofReader} from "./ProofReader.sol";

/// @title Sumcheck
/// @notice `slop_sumcheck::partially_verify_sumcheck_proof`, which checks a sumcheck's rounds and leaves its final
///         evaluation to the caller, and the `PartialSumcheckProof` it reads.
/// @notice A proof's layout: a 16-bit count of round polynomials, then each as an 8-bit count of coefficients
///         and its coefficients from the constant one; the claimed sum; a 16-bit dimension and the point's
///         coordinates; the evaluation there.
library Sumcheck {
    using KoalaBear for uint256;
    using ProofReader for ProofReader.Reader;
    using Challenger for Challenger.State;

    /// @notice A `PartialSumcheckProof`.
    struct Proof {
        uint256[][] polys;
        uint256 claimedSum;
        uint256[] point;
        uint256 eval;
    }

    error InvalidProofShape();
    error SumcheckRoundInconsistency();
    error InconsistencyWithClaimedSum();
    error InconsistencyWithEval();

    function read(ProofReader.Reader memory r) internal pure returns (Proof memory p) {
        uint256 n = r.u16();
        p.polys = new uint256[][](n);
        for (uint256 i = 0; i < n; ++i) {
            p.polys[i] = r.exts(r.u8());
        }
        p.claimedSum = r.ext();
        p.point = r.exts(r.u16());
        p.eval = r.ext();
    }

    /// @notice The value of the polynomial with coefficients `c` at `x`, by Horner's rule.
    function evalAt(uint256[] memory c, uint256 x) internal pure returns (uint256 acc) {
        for (uint256 i = c.length; i > 0; --i) {
            acc = acc.eMul(x).eAdd(c[i - 1]);
        }
    }

    /// @notice The polynomial's value at 0 plus its value at 1.
    function evalZeroPlusOne(uint256[] memory c) internal pure returns (uint256 s) {
        if (c.length == 0) return 0;
        s = c[0];
        for (uint256 i = 0; i < c.length; ++i) {
            s = s.eAdd(c[i]);
        }
    }

    /// @notice Checks `p`'s rounds as SP1 does, observing each round polynomial and sampling each challenge; the
    ///         point it samples, its last challenge first, must be the proof's. Leaves `p.eval` for the caller.
    function partiallyVerify(
        Proof memory p,
        Challenger.State memory c,
        uint256 expectedVariables,
        uint256 expectedDegree
    ) internal view {
        uint256 n = p.polys.length;
        if (n != p.point.length || n != expectedVariables || expectedVariables == 0) revert InvalidProofShape();
        uint256[] memory first = p.polys[0];
        if (evalZeroPlusOne(first) != p.claimedSum) revert InconsistencyWithClaimedSum();
        if (first.length != expectedDegree + 1) revert InvalidProofShape();
        _observeAll(c, first);
        uint256[] memory previous = first;
        for (uint256 i = 1; i < n; ++i) {
            uint256[] memory poly = p.polys[i];
            if (poly.length != expectedDegree + 1) revert InvalidProofShape();
            uint256 alpha = c.sampleExt();
            // The point's coordinates go in front: the i-th challenge sampled is coordinate n - 1 - i.
            if (p.point[n - i] != alpha) revert InvalidProofShape();
            if (evalAt(previous, alpha) != evalZeroPlusOne(poly)) revert SumcheckRoundInconsistency();
            _observeAll(c, poly);
            previous = poly;
        }
        uint256 last = c.sampleExt();
        if (p.point[0] != last) revert InvalidProofShape();
        if (evalAt(previous, last) != p.eval) revert InconsistencyWithEval();
    }

    function _observeAll(Challenger.State memory c, uint256[] memory es) private view {
        for (uint256 i = 0; i < es.length; ++i) {
            c.observeExt(es[i]);
        }
    }
}
