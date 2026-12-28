// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {console} from "forge-std/Test.sol";

import {Challenger, IPoseidon2} from "../../src/sp1/Challenger.sol";
import {JaggedEval} from "../../src/sp1/JaggedEval.sol";
import {KoalaBear} from "../../src/sp1/KoalaBear.sol";
import {Multilinear} from "../../src/sp1/Multilinear.sol";
import {Sumcheck} from "../../src/sp1/Sumcheck.sol";
import {Sp1Stage} from "../../src/sp1/Sp1Stages.sol";
import {Sp1Phases} from "../../src/sp1/Sp1StepVerifier.sol";
import {CompressShape} from "../../src/sp1/generated/CompressShape.sol";
import {Sp1VerifierHarness} from "./Sp1Verifier.t.sol";

/// @notice The gas of the widest proof the compress shapes admit, against a transaction's 32 million.
/// @notice The jagged reduction holds a trace's padded area at most 2^29 (`Jagged`'s `logM` below 30), so the dense
///         commitment stacks at most 2^29 / 2^LOG_STACKING_HEIGHT columns. Three transactions grow with the shape: the
///         dense commitment's, which reads, observes and combines one batch evaluation a column and carries a batching
///         coefficient a column in its state, each query's, which reads, hashes and folds one element a column and
///         takes that state, and the jagged part's, which grows with `logM`, 27 for the fixture and 29 at the widest
///         shape, by two jagged sumcheck rounds, four evaluation sumcheck rounds and two branching program layers.
///         This test adds what the growth costs, measured with the verifier's own challenger, hash and arithmetic, to
///         the fixture's measured transactions. Each figure includes the transaction's 21,000 base gas and its
///         calldata, which a `gasleft()` difference inside a test leaves out.
contract Sp1VerifierWidestTest is Sp1VerifierHarness {
    using Challenger for Challenger.State;
    using KoalaBear for uint256;

    /// @notice What a nonzero calldata byte costs.
    uint256 internal constant CALLDATA_BYTE = 16;
    /// @notice What every transaction costs before it runs.
    uint256 internal constant BASE_GAS = 21_000;
    /// @notice The fixture's `logM`, and the widest shape's.
    uint256 internal constant FIXTURE_LOG_M = 27;
    uint256 internal constant WIDEST_LOG_M = 29;

    event State(bytes state);

    function test_theWidestShapeFitsATransaction() public {
        uint256 widest = (1 << 29) >> CompressShape.LOG_STACKING_HEIGHT;
        uint256 columns = _batchColumns(_part("basefold"));
        uint256 extra = widest - columns;
        (uint256 basefoldGas, uint256 queryGas, uint256 jaggedGas) = _fixtureGas();
        IPoseidon2 hasher = Sp1Stage(address(verifier.headerStage())).hasher();

        uint256 basefold = basefoldGas + _observeGas(hasher, extra) + _batchingGas(widest) + _combineGas(extra)
            + _stateGas(widest) + extra * 16 * CALLDATA_BYTE;
        uint256 perQuery = _hashGas(hasher, widest) + _foldRowGas(extra) + extra * 4 * CALLDATA_BYTE;
        uint256 queries = queryGas + 2 * perQuery + _stateGas(widest);
        uint256 jagged = jaggedGas + _jaggedGrowthGas(hasher);
        console.log("widest columns", widest, "fixture columns", columns);
        console.log("dense commitment's transaction at the widest shape", basefold);
        console.log("two queries' transaction at the widest shape", queries);
        vm.snapshotValue("Sp1StepVerifier", "widestDenseCommitment", basefold);
        console.log("jagged part's transaction at the widest shape", jagged);
        vm.snapshotValue("Sp1StepVerifier", "widestTwoQueries", queries);
        vm.snapshotValue("Sp1StepVerifier", "widestJagged", jagged);
        assertLe(basefold, TX_GAS, "the dense commitment's transaction fits");
        assertLe(queries, TX_GAS, "a transaction of two queries fits");
        assertLe(jagged, TX_GAS, "the jagged part's transaction fits");
    }

    /// @notice The gas of a transaction that used `used` inside the test and sent `data`: its base gas and calldata
    ///         are added.
    function _transaction(uint256 used, bytes memory data) internal pure returns (uint256) {
        uint256 calldataGas;
        for (uint256 i = 0; i < data.length; ++i) {
            calldataGas += data[i] == 0 ? 4 : CALLDATA_BYTE;
        }
        return used + BASE_GAS + calldataGas;
    }

    /// @notice The fixture's dense commitment transaction's gas, its costliest query transaction's and its jagged
    ///         part's, each with its base and calldata gas.
    function _fixtureGas() internal returns (uint256 basefoldGas, uint256 queryGas, uint256 jaggedGas) {
        uint256 session = verifier.open(program, statement);
        bytes[] memory parts = _transcript();
        uint256 phase = Sp1Phases.HEADER;
        bytes memory state;
        for (uint256 i = 0; i < parts.length; ++i) {
            bytes memory sent = abi.encodeCall(verifier.advance, (session, phase, state, parts[i]));
            uint256 used;
            (phase, state, used) = _advance(session, phase, state, parts[i]);
            basefoldGas = _transaction(used, sent);
            if (i == parts.length - 2) jaggedGas = basefoldGas;
        }
        for (uint256 g = 0; g < _queryGroups(); ++g) {
            (uint256[] memory positions, bytes memory openings) = _queryGroup(g);
            uint256 before = gasleft();
            verifier.query(session, state, positions, openings);
            uint256 used =
                _transaction(before - gasleft(), abi.encodeCall(verifier.query, (session, state, positions, openings)));
            if (used > queryGas) queryGas = used;
        }
    }

    /// @notice What the jagged part's transaction gains from `logM` 27 to 29: two more jagged sumcheck rounds and four
    ///         more evaluation sumcheck rounds, each observing a round polynomial of three extension elements,
    ///         sampling a challenge and checking the round, and two more layers of the branching program with their
    ///         equality tables.
    function _jaggedGrowthGas(IPoseidon2 hasher) internal view returns (uint256 gasUsed) {
        uint256 rounds = 3 * (WIDEST_LOG_M - FIXTURE_LOG_M);
        Challenger.State memory c = Challenger.fresh(hasher);
        uint256[] memory poly = new uint256[](3);
        (poly[0], poly[1], poly[2]) = (1, 2, 3);
        uint256 before = gasleft();
        for (uint256 i = 0; i < rounds; ++i) {
            for (uint256 k = 0; k < 3; ++k) {
                c.observeExt(poly[k]);
            }
            uint256 alpha = c.sampleExt();
            Sumcheck.evalAt(poly, alpha);
            Sumcheck.evalZeroPlusOne(poly);
        }
        gasUsed = before - gasleft() + rounds * 3 * 16 * CALLDATA_BYTE;
        gasUsed += _branchingGas(WIDEST_LOG_M) - _branchingGas(FIXTURE_LOG_M);
    }

    /// @notice The branching program and the equality tables over `logM`'s halves, on points of nonzero coordinates.
    function _branchingGas(uint256 logM) internal view returns (uint256) {
        uint256[] memory row = new uint256[](logM);
        uint256[] memory lower = new uint256[](logM + 1);
        uint256[] memory upper = new uint256[](logM + 1);
        for (uint256 i = 0; i < logM; ++i) {
            row[i] = i + 2;
        }
        for (uint256 i = 0; i <= logM; ++i) {
            (lower[i], upper[i]) = (i + 3, i + 5);
        }
        uint256 before = gasleft();
        JaggedEval.eqTables(lower);
        JaggedEval.eqTables(upper);
        JaggedEval.branchingProgram(row, row, lower, upper);
        return before - gasleft();
    }

    /// @notice The batch evaluations a dense commitment part opens with: a 16-bit count of rounds, each a 32-bit count
    ///         and its 16-byte extension elements.
    function _batchColumns(bytes memory part) internal pure returns (uint256 columns) {
        uint256 rounds = (uint256(uint8(part[0])) << 8) | uint8(part[1]);
        uint256 offset = 2;
        for (uint256 i = 0; i < rounds; ++i) {
            uint256 n;
            for (uint256 k = 0; k < 4; ++k) {
                n = (n << 8) | uint8(part[offset + k]);
            }
            columns += n;
            offset += 4 + 16 * n;
        }
    }

    function _observeGas(IPoseidon2 hasher, uint256 n) internal view returns (uint256) {
        Challenger.State memory c = Challenger.fresh(hasher);
        uint256 before = gasleft();
        for (uint256 i = 0; i < n; ++i) {
            c.observeExt(i);
        }
        return before - gasleft();
    }

    /// @notice The batching coefficients' table over the widest shape's point, and the stacking check's evaluation of
    ///         its evaluations, each in full.
    function _batchingGas(uint256 widest) internal view returns (uint256) {
        uint256 dimension;
        while ((1 << dimension) < widest) {
            ++dimension;
        }
        uint256[] memory point = new uint256[](dimension);
        uint256[] memory values = new uint256[](widest);
        for (uint256 i = 0; i < widest; ++i) {
            values[i] = i + 1;
        }
        for (uint256 i = 0; i < dimension; ++i) {
            point[i] = i + 2;
        }
        uint256 before = gasleft();
        Multilinear.partialLagrange(point);
        Multilinear.evaluatePadded(values, point);
        return before - gasleft();
    }

    function _combineGas(uint256 n) internal view returns (uint256) {
        uint256 acc;
        uint256 before = gasleft();
        for (uint256 i = 0; i < n; ++i) {
            acc = acc.eAdd(uint256(i + 1).eMul(i + 3));
        }
        return before - gasleft();
    }

    /// @notice The batching coefficients the widest state carries, each a word, emitted and hashed in full.
    function _stateGas(uint256 widest) internal returns (uint256) {
        bytes memory state = abi.encode(new uint256[](widest));
        uint256 before = gasleft();
        emit State(state);
        keccak256(state);
        return before - gasleft() + state.length * CALLDATA_BYTE;
    }

    /// @notice A query's rows at the widest shape, hashed in two rounds with a permutation of rounding each.
    function _hashGas(IPoseidon2 hasher, uint256 widest) internal view returns (uint256) {
        uint256[] memory half = new uint256[](widest / 2);
        uint256 before = gasleft();
        hasher.hash(half);
        hasher.hash(half);
        uint256[16] memory lanes;
        hasher.permute(lanes);
        hasher.permute(lanes);
        return before - gasleft();
    }

    function _foldRowGas(uint256 n) internal view returns (uint256) {
        uint256 acc;
        uint256 before = gasleft();
        for (uint256 i = 0; i < n; ++i) {
            acc = acc.eAdd(uint256(i + 1).eMulBase(i + 3));
        }
        return before - gasleft();
    }
}
