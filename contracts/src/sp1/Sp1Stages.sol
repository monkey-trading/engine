// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Basefold} from "./Basefold.sol";
import {BasefoldQueries} from "./BasefoldQueries.sol";
import {Challenger, IPoseidon2} from "./Challenger.sol";
import {GkrFinish} from "./GkrFinish.sol";
import {Header} from "./Header.sol";
import {Jagged} from "./Jagged.sol";
import {JaggedEval} from "./JaggedEval.sol";
import {KoalaBear} from "./KoalaBear.sol";
import {LogupGkr} from "./LogupGkr.sol";
import {Openings} from "./Openings.sol";
import {ProofReader} from "./ProofReader.sol";
import {RunStates} from "./RunStates.sol";
import {ISp1QueryStage, ISp1Stage, Sp1Phases} from "./Sp1StepVerifier.sol";
import {Zerocheck} from "./Zerocheck.sol";
import {ICompressConstraints} from "./ICompressConstraints.sol";
import {CompressAir} from "./generated/CompressAir.sol";
import {CompressShape} from "./generated/CompressShape.sol";

/// @notice What every stage holds: the hash it calls.
abstract contract Sp1Stage {
    using ProofReader for ProofReader.Reader;

    IPoseidon2 public immutable hasher;

    error NotGenesis();
    error PublicValuesMismatch();
    error OpeningsMismatch();

    constructor(IPoseidon2 hasher_) {
        hasher = hasher_;
    }

    /// @notice Reads the public values again and holds them to the hash the header kept.
    function _publicValues(ProofReader.Reader memory r, bytes32 expected) internal pure returns (uint256[] memory pv) {
        pv = r.bases(r.u16());
        if (keccak256(abi.encodePacked(pv)) != expected) revert PublicValuesMismatch();
    }

    /// @notice Reads openings again and holds them to the hash a phase before kept.
    function _openings(ProofReader.Reader memory r, bool gkr, bytes32 expected)
        internal
        pure
        returns (Openings.Chips memory o)
    {
        o = Openings.read(r, gkr);
        if (Openings.hash(o) != expected) revert OpeningsMismatch();
    }
}

/// @title Sp1HeaderStage
/// @notice From the genesis state: the header (`Header`), then the GKR proof's start (`LogupGkr.start`) and a
///         16-bit count of its layers, which must be one fewer than `MAX_LOG_ROW_COUNT`, the trace point's dimension.
contract Sp1HeaderStage is Sp1Stage, ISp1Stage {
    using ProofReader for ProofReader.Reader;

    error InvalidRounds();

    constructor(IPoseidon2 hasher_) Sp1Stage(hasher_) {}

    function step(bytes32 program, bytes32 statementDigest, bytes calldata state, bytes calldata part)
        external
        view
        returns (uint256, bytes memory)
    {
        if (state.length != 0) revert NotGenesis();
        ProofReader.Reader memory r = ProofReader.reader(part);
        Challenger.State memory c = Challenger.fresh(hasher);
        Header.Out memory h = Header.check(hasher, c, r, program, statementDigest);
        RunStates.Gkr memory g;
        LogupGkr.Claim memory claim;
        (g.alpha, g.betaSeed, claim) =
            LogupGkr.start(c, r, CompressShape.INTERACTION_VARIABLES, CompressShape.BETA_SEED_DIMENSION);
        if (r.u16() + 1 != CompressShape.MAX_LOG_ROW_COUNT) revert InvalidRounds();
        r.finish();
        g.challenger = Challenger.pack(c);
        g.preprocessedCommitment = h.preprocessedCommitment;
        g.mainCommitment = h.mainCommitment;
        g.heights = h.heights;
        g.publicValuesHash = h.publicValuesHash;
        g.point = claim.point;
        g.numerator = claim.numerator;
        g.denominator = claim.denominator;
        return (Sp1Phases.GKR, abi.encode(g));
    }
}

/// @title Sp1GkrStage
/// @notice The GKR proof's layers: an 8-bit count of layers and each layer (`LogupGkr.round`); once every layer is
///         checked, the trace's claim (`GkrFinish`).
contract Sp1GkrStage is Sp1Stage, ISp1Stage {
    using ProofReader for ProofReader.Reader;

    error TooManyRounds();

    constructor(IPoseidon2 hasher_) Sp1Stage(hasher_) {}

    function step(bytes32, bytes32, bytes calldata state, bytes calldata part)
        external
        view
        returns (uint256, bytes memory)
    {
        RunStates.Gkr memory g = abi.decode(state, (RunStates.Gkr));
        ProofReader.Reader memory r = ProofReader.reader(part);
        Challenger.State memory c = Challenger.unpack(g.challenger, hasher);
        LogupGkr.Claim memory claim = LogupGkr.Claim(g.point, g.numerator, g.denominator);
        uint256 layers = r.u8();
        uint256 total = CompressShape.MAX_LOG_ROW_COUNT - 1;
        if (g.round + layers > total) revert TooManyRounds();
        for (uint256 i = 0; i < layers; ++i) {
            LogupGkr.round(c, r, g.round + i, CompressShape.INTERACTION_VARIABLES, claim);
        }
        g.round += layers;
        if (g.round < total) {
            r.finish();
            g.challenger = Challenger.pack(c);
            (g.point, g.numerator, g.denominator) = (claim.point, claim.numerator, claim.denominator);
            return (Sp1Phases.GKR, abi.encode(g));
        }
        (uint256[] memory tracePoint, Openings.Chips memory openings) =
            GkrFinish.finish(c, r, claim, g.alpha, g.betaSeed, g.heights);
        r.finish();
        RunStates.Zerocheck memory z = RunStates.Zerocheck(
            Challenger.pack(c),
            g.preprocessedCommitment,
            g.mainCommitment,
            g.heights,
            g.publicValuesHash,
            tracePoint,
            Openings.hash(openings)
        );
        return (Sp1Phases.ZEROCHECK, abi.encode(z));
    }
}

/// @title Sp1ZerocheckStage
/// @notice The zerocheck (`Zerocheck`), after the public values again (a 16-bit count and them) and the GKR proof's
///         trace evaluations again (`Openings`, the GKR layout).
contract Sp1ZerocheckStage is Sp1Stage, ISp1Stage {
    /// @notice The evaluators of the chips' constraints (`generated/CompressConstraints.sol`), as
    ///         `CompressAir.evaluator` numbers them.
    ICompressConstraints[] public evaluators;

    error EvaluatorCount(uint256 count);

    constructor(IPoseidon2 hasher_, ICompressConstraints[] memory evaluators_) Sp1Stage(hasher_) {
        if (evaluators_.length != CompressAir.EVALUATORS) revert EvaluatorCount(evaluators_.length);
        evaluators = evaluators_;
    }

    function step(bytes32, bytes32, bytes calldata state, bytes calldata part)
        external
        view
        returns (uint256, bytes memory)
    {
        RunStates.Zerocheck memory z = abi.decode(state, (RunStates.Zerocheck));
        ProofReader.Reader memory r = ProofReader.reader(part);
        Challenger.State memory c = Challenger.unpack(z.challenger, hasher);
        Zerocheck.Inputs memory input;
        input.publicValues = _publicValues(r, z.publicValuesHash);
        input.gkrOpenings = _openings(r, true, z.gkrOpeningsHash);
        input.heights = z.heights;
        input.gkrPoint = z.gkrPoint;
        input.evaluators = evaluators;
        (uint256[] memory point, Openings.Chips memory opened) = Zerocheck.verify(c, r, input);
        ProofReader.finish(r);
        RunStates.Jagged memory j = RunStates.Jagged(
            Challenger.pack(c), z.preprocessedCommitment, z.mainCommitment, z.heights, point, Openings.hash(opened)
        );
        return (Sp1Phases.JAGGED, abi.encode(j));
    }
}

/// @title Sp1JaggedStage
/// @notice The jagged commitment's check (`Jagged`, `JaggedEval`) of the zerocheck's opened values, given again
///         (`Openings`, the zerocheck layout), and the shard's own checks of the jagged tables against its chips.
contract Sp1JaggedStage is Sp1Stage, ISp1Stage {
    using KoalaBear for uint256;

    error InvalidShape();
    error JaggedEvalProofVerificationFailed();

    constructor(IPoseidon2 hasher_) Sp1Stage(hasher_) {}

    function step(bytes32, bytes32, bytes calldata state, bytes calldata part)
        external
        view
        returns (uint256, bytes memory)
    {
        RunStates.Jagged memory j = abi.decode(state, (RunStates.Jagged));
        ProofReader.Reader memory r = ProofReader.reader(part);
        Challenger.State memory c = Challenger.unpack(j.challenger, hasher);
        Openings.Chips memory opened = _openings(r, false, j.openingsHash);
        Jagged.Proof memory p = Jagged.read(r);
        uint256[][] memory claims = _claims(opened);
        _checkTables(p, j.heights);
        uint256[] memory commitments = new uint256[](2);
        commitments[0] = j.preprocessedCommitment;
        commitments[1] = j.mainCommitment;
        Jagged.Reduced memory reduced = Jagged.reduce(
            hasher,
            c,
            p,
            commitments,
            j.zerocheckPoint,
            claims,
            CompressShape.MAX_LOG_ROW_COUNT,
            CompressShape.LOG_STACKING_HEIGHT
        );
        uint256 jaggedEval = JaggedEval.evaluate(
            c, p.evalSumcheck, reduced.prefixSums, p.logM, j.zerocheckPoint, reduced.zCol, reduced.zTrace
        );
        if (p.expectedEval.eMul(jaggedEval) != reduced.traceClaim) revert JaggedEvalProofVerificationFailed();
        ProofReader.finish(r);
        RunStates.Basefold memory b = RunStates.Basefold(
            Challenger.pack(c), p.originalCommitments, reduced.totalAreas, reduced.zTrace, p.expectedEval
        );
        return (Sp1Phases.BASEFOLD, abi.encode(b));
    }

    /// @notice The claims of each round: the preprocessed openings of every chip that has any, then every chip's
    ///         main openings.
    function _claims(Openings.Chips memory opened) private pure returns (uint256[][] memory claims) {
        uint256 preprocessed;
        uint256 main;
        for (uint256 i = 0; i < opened.main.length; ++i) {
            preprocessed += opened.preprocessed[i].length;
            main += opened.main[i].length;
        }
        claims = new uint256[][](2);
        claims[0] = new uint256[](preprocessed);
        claims[1] = new uint256[](main);
        (uint256 a, uint256 b) = (0, 0);
        for (uint256 i = 0; i < opened.main.length; ++i) {
            for (uint256 k = 0; k < opened.preprocessed[i].length; ++k) {
                claims[0][a++] = opened.preprocessed[i][k];
            }
            for (uint256 k = 0; k < opened.main[i].length; ++k) {
                claims[1][b++] = opened.main[i][k];
            }
        }
    }

    /// @notice `verify_shard`'s checks of the jagged tables: two rounds, the preprocessed round's tables the chips
    ///         with preprocessed columns, the main round's every chip, each with its chip's height and width, before
    ///         the two padding tables.
    function _checkTables(Jagged.Proof memory p, uint256[] memory heights) private pure {
        if (p.rowCounts.length != 2) revert InvalidShape();
        uint256 k;
        uint256 n = CompressShape.NUM_CHIPS;
        for (uint256 i = 0; i < n; ++i) {
            (, uint256 preprocessedWidth) = CompressShape.widths(i);
            if (preprocessedWidth == 0) continue;
            if (
                k >= p.rowCounts[0].length || p.columnCounts[0][k] != preprocessedWidth
                    || p.rowCounts[0][k] != heights[i]
            ) {
                revert InvalidShape();
            }
            ++k;
        }
        if (p.rowCounts[0].length != k + 2) revert InvalidShape();
        if (p.rowCounts[1].length != n + 2) revert InvalidShape();
        for (uint256 i = 0; i < n; ++i) {
            (uint256 mainWidth,) = CompressShape.widths(i);
            if (p.columnCounts[1][i] != mainWidth || p.rowCounts[1][i] != heights[i]) revert InvalidShape();
        }
    }
}

/// @title Sp1BasefoldStage
/// @notice The dense commitment's check up to its queries (`Basefold.transcript`).
contract Sp1BasefoldStage is Sp1Stage, ISp1Stage {
    constructor(IPoseidon2 hasher_) Sp1Stage(hasher_) {}

    function step(bytes32, bytes32, bytes calldata state, bytes calldata part)
        external
        view
        returns (uint256, bytes memory)
    {
        RunStates.Basefold memory b = abi.decode(state, (RunStates.Basefold));
        ProofReader.Reader memory r = ProofReader.reader(part);
        Challenger.State memory c = Challenger.unpack(b.challenger, hasher);
        Basefold.Params memory params = Basefold.Params(
            CompressShape.LOG_STACKING_HEIGHT,
            CompressShape.LOG_BLOWUP,
            CompressShape.NUM_QUERIES,
            CompressShape.POW_BITS
        );
        RunStates.Queries memory q;
        (q.terms, q.indices) =
            Basefold.transcript(hasher, c, r, params, b.originalCommitments, b.totalAreas, b.point, b.expectedEval);
        ProofReader.finish(r);
        q.challenger = Challenger.pack(c);
        return (Sp1Phases.QUERIES, abi.encode(q));
    }
}

/// @title Sp1QueryStage
/// @notice A run's queries at the positions given, each read in turn from the openings (`BasefoldQueries`).
contract Sp1QueryStage is Sp1Stage, ISp1QueryStage {
    constructor(IPoseidon2 hasher_) Sp1Stage(hasher_) {}

    function check(bytes calldata state, uint256[] calldata positions, bytes calldata openings) external view {
        RunStates.Queries memory q = abi.decode(state, (RunStates.Queries));
        ProofReader.Reader memory r = ProofReader.reader(openings);
        for (uint256 i = 0; i < positions.length; ++i) {
            BasefoldQueries.check(hasher, q.terms, q.indices[positions[i]], r);
        }
        ProofReader.finish(r);
    }
}
