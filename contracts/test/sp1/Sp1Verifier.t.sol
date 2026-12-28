// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test, Vm} from "forge-std/Test.sol";

import {IPoseidon2} from "../../src/sp1/Challenger.sol";
import {
    Sp1BasefoldStage,
    Sp1GkrStage,
    Sp1HeaderStage,
    Sp1JaggedStage,
    Sp1QueryStage,
    Sp1ZerocheckStage
} from "../../src/sp1/Sp1Stages.sol";
import {ICompressConstraints} from "../../src/sp1/ICompressConstraints.sol";
import {RunStates} from "../../src/sp1/RunStates.sol";
import {CompressConstraints0, CompressConstraints1} from "../../src/sp1/generated/CompressConstraints.sol";
import {ISp1QueryStage, ISp1Stage, Sp1Phases, Sp1StepVerifier} from "../../src/sp1/Sp1StepVerifier.sol";
import {FirstVerifiedDecides} from "../mocks/FirstVerifiedDecides.sol";
import {ReleaseProgramsRecord} from "../mocks/ReleaseProgramsRecord.sol";

/// @notice Deploys the verifier and runs a fixture proof's parts through it.
abstract contract Sp1VerifierHarness is Test {
    /// @notice The most gas one Arbitrum transaction may use.
    uint256 internal constant TX_GAS = 32_000_000;

    Sp1StepVerifier internal verifier;
    ReleaseProgramsRecord internal programs;
    string internal constant DIR = "test/fixtures/sp1/proof/";
    bytes internal statement;
    bytes32 internal program;
    bytes32 internal release;

    function setUp() public virtual {
        IPoseidon2 hasher = IPoseidon2(deployCode("Poseidon2KoalaBear.sol:Poseidon2KoalaBear"));
        programs = new ReleaseProgramsRecord();
        ISp1Stage[5] memory stages = [
            ISp1Stage(address(new Sp1HeaderStage(hasher))),
            ISp1Stage(address(new Sp1GkrStage(hasher))),
            ISp1Stage(address(new Sp1ZerocheckStage(hasher, _evaluators()))),
            ISp1Stage(address(new Sp1JaggedStage(hasher))),
            ISp1Stage(address(new Sp1BasefoldStage(hasher)))
        ];
        verifier = new Sp1StepVerifier(programs, stages, ISp1QueryStage(address(new Sp1QueryStage(hasher))));
        string memory meta = _meta();
        statement = vm.parseJsonBytes(meta, ".statement");
        program = vm.parseJsonBytes32(meta, ".program");
        release = _word(statement, 3);
        programs.record(release, program);
    }

    function _evaluators() internal returns (ICompressConstraints[] memory e) {
        e = new ICompressConstraints[](2);
        e[0] = new CompressConstraints0();
        e[1] = new CompressConstraints1();
    }

    function _word(bytes memory b, uint256 i) internal pure returns (bytes32 w) {
        assembly ("memory-safe") {
            w := mload(add(add(b, 32), mul(32, i)))
        }
    }

    function _meta() internal view returns (string memory) {
        return vm.readFile(string.concat(DIR, "meta.json"));
    }

    /// @notice The fixture's part `name`, as its file holds it.
    function _part(string memory name) internal view returns (bytes memory) {
        return vm.readFileBinary(string.concat(DIR, name, ".bin"));
    }

    /// @notice The transcript parts' names, in order.
    function _transcriptNames() internal view returns (string[] memory names) {
        uint256 gkr = vm.parseJsonUint(_meta(), ".gkrParts");
        names = new string[](4 + gkr);
        names[0] = "header";
        for (uint256 i = 0; i < gkr; ++i) {
            names[1 + i] = string.concat("gkr-", vm.toString(i));
        }
        names[1 + gkr] = "zerocheck";
        names[2 + gkr] = "jagged";
        names[3 + gkr] = "basefold";
    }

    /// @notice The transcript parts in order.
    function _transcript() internal view returns (bytes[] memory parts) {
        string[] memory names = _transcriptNames();
        parts = new bytes[](names.length);
        for (uint256 i = 0; i < names.length; ++i) {
            parts[i] = _part(names[i]);
        }
    }

    function _queryGroups() internal view returns (uint256 n) {
        n = abi.decode(vm.parseJson(_meta(), ".queryPositions"), (uint256[][])).length;
    }

    function _queryGroup(uint256 g) internal view returns (uint256[] memory positions, bytes memory openings) {
        positions = vm.parseJsonUintArray(_meta(), string.concat(".queryPositions[", vm.toString(g), "]"));
        openings = _part(string.concat("queries-", vm.toString(g)));
    }

    /// @notice Advances `session` from `phase` and `state` by `part`, returning the state its event names and the
    ///         gas the call used.
    function _advance(uint256 session, uint256 phase, bytes memory state, bytes memory part)
        internal
        returns (uint256 nextPhase, bytes memory nextState, uint256 gasUsed)
    {
        vm.recordLogs();
        uint256 before = gasleft();
        verifier.advance(session, phase, state, part);
        gasUsed = before - gasleft();
        Vm.Log[] memory logs = vm.getRecordedLogs();
        for (uint256 i = 0; i < logs.length; ++i) {
            if (logs[i].topics[0] == Sp1StepVerifier.Advanced.selector) {
                (nextPhase, nextState) = abi.decode(logs[i].data, (uint256, bytes));
            }
        }
    }

    /// @notice Runs the whole transcript of the fixture in `session`, returning the queries' state.
    function _runTranscript(uint256 session, bool snapshot) internal returns (bytes memory state) {
        bytes[] memory parts = _transcript();
        uint256 phase = Sp1Phases.HEADER;
        for (uint256 i = 0; i < parts.length; ++i) {
            uint256 gasUsed;
            (phase, state, gasUsed) = _advance(session, phase, state, parts[i]);
            if (snapshot) vm.snapshotValue("Sp1StepVerifier", string.concat("transcript", vm.toString(i)), gasUsed);
            assertLe(gasUsed, TX_GAS, "a transcript transaction fits Arbitrum's limit");
        }
        assertEq(phase, Sp1Phases.QUERIES, "the transcript ends at the queries");
    }

    function _runQueries(uint256 session, bytes memory state, bool snapshot) internal {
        uint256 groups = _queryGroups();
        uint256 most;
        for (uint256 g = 0; g < groups; ++g) {
            (uint256[] memory positions, bytes memory openings) = _queryGroup(g);
            uint256 before = gasleft();
            verifier.query(session, state, positions, openings);
            uint256 gasUsed = before - gasleft();
            assertLe(gasUsed, TX_GAS, "a query transaction fits Arbitrum's limit");
            if (gasUsed > most) most = gasUsed;
        }
        if (snapshot) {
            vm.snapshotValue("Sp1StepVerifier", "queryTransactions", groups);
            vm.snapshotValue("Sp1StepVerifier", "queryMostGas", most);
        }
    }
}

/// @notice SP1 6.10's compressed proof of the fixture guest, verified on chain across its transactions.
contract Sp1VerifierTest is Sp1VerifierHarness {
    function test_fixtureProofVerifiesAcrossItsTransactions() public {
        uint256 session = verifier.open(program, statement);
        assertFalse(verifier.verified(session));
        bytes memory state = _runTranscript(session, true);
        _runQueries(session, state, true);
        assertTrue(verifier.verified(session), "every query checked verifies the session");
    }

    function _checkpoint(string memory phase) internal view returns (uint256[4] memory words) {
        uint256[] memory w = vm.parseJsonUintArray(_meta(), string.concat(".checkpoints.", phase));
        for (uint256 i = 0; i < 4; ++i) {
            words[i] = w[i];
        }
    }

    function _assertChallenger(uint256[4] memory got, string memory phase) internal view {
        uint256[4] memory want = _checkpoint(phase);
        for (uint256 i = 0; i < 4; ++i) {
            assertEq(got[i], want[i], string.concat("the challenger after the ", phase, " is SP1's"));
        }
    }

    /// @notice Each phase leaves the challenger where SP1's own verifier, run piece by piece, leaves it.
    function test_transcriptMatchesSp1AtEachPhase() public {
        uint256 session = verifier.open(program, statement);
        bytes[] memory parts = _transcript();
        uint256 phase = Sp1Phases.HEADER;
        bytes memory state;
        for (uint256 i = 0; i < parts.length; ++i) {
            (phase, state,) = _advance(session, phase, state, parts[i]);
            if (phase == Sp1Phases.ZEROCHECK) {
                _assertChallenger(abi.decode(state, (RunStates.Zerocheck)).challenger, "gkr");
            } else if (phase == Sp1Phases.JAGGED) {
                _assertChallenger(abi.decode(state, (RunStates.Jagged)).challenger, "zerocheck");
            } else if (phase == Sp1Phases.QUERIES) {
                _assertChallenger(abi.decode(state, (RunStates.Queries)).challenger, "basefold");
            }
        }
    }
}

/// @notice What the verifier refuses: a program the release record does not name, a statement the proof does not
///         commit, an altered proof, and a state no run reached.
contract Sp1VerifierRefusalsTest is Sp1VerifierHarness {
    function test_unregisteredProgramIsRefused() public {
        bytes32 other = bytes32(uint256(program) ^ 1);
        vm.expectRevert(abi.encodeWithSelector(Sp1StepVerifier.UnregisteredProgram.selector, release, other));
        verifier.open(other, statement);
        vm.expectRevert(abi.encodeWithSelector(Sp1StepVerifier.UnregisteredProgram.selector, release, bytes32(0)));
        verifier.open(bytes32(0), statement);
        // A statement of a release the record names nothing for.
        bytes memory unrecorded = bytes.concat(statement);
        unrecorded[100] = bytes1(uint8(unrecorded[100]) ^ 1);
        vm.expectRevert(
            abi.encodeWithSelector(Sp1StepVerifier.UnregisteredProgram.selector, _word(unrecorded, 3), program)
        );
        verifier.open(program, unrecorded);
    }

    function test_statementOfAnotherLengthIsRefused() public {
        vm.expectRevert(abi.encodeWithSelector(Sp1StepVerifier.StatementLength.selector, statement.length + 1));
        verifier.open(program, bytes.concat(statement, hex"00"));
    }

    /// @notice A statement the proof does not commit, here another step, fails at the header.
    function test_alteredStatementIsRefused() public {
        bytes memory altered = bytes.concat(statement);
        altered[159] = bytes1(uint8(altered[159]) ^ 1);
        uint256 session = verifier.open(program, altered);
        vm.expectRevert();
        verifier.advance(session, Sp1Phases.HEADER, "", _part("header"));
    }

    /// @notice A byte flipped in any part leaves the session unverified: some transaction of the run reverts.
    function test_alteredProofIsRefused() public {
        bytes[] memory parts = _transcript();
        // One flip in each transcript part, past its first bytes, and one in the first queries.
        for (uint256 k = 0; k <= parts.length; ++k) {
            uint256 session = verifier.open(program, statement);
            assertFalse(_runWithFlip(session, parts, k), "an altered proof never verifies");
        }
    }

    /// @notice Runs the fixture with one byte of part `k` flipped (the queries' first group when `k` is past the
    ///         transcript), returning whether the session verified; a reverting transaction ends the run.
    function _runWithFlip(uint256 session, bytes[] memory parts, uint256 k) internal returns (bool) {
        uint256 phase = Sp1Phases.HEADER;
        bytes memory state;
        for (uint256 i = 0; i < parts.length; ++i) {
            bytes memory part = bytes.concat(parts[i]);
            if (i == k) part[part.length / 2] = bytes1(uint8(part[part.length / 2]) ^ 0x01);
            try verifier.advance(session, phase, state, part) {
                (phase, state) = _nextState(session, phase, state, part);
            } catch {
                return false;
            }
        }
        for (uint256 g = 0; g < _queryGroups(); ++g) {
            (uint256[] memory positions, bytes memory openings) = _queryGroup(g);
            if (k == parts.length && g == 0) {
                openings[openings.length / 2] = bytes1(uint8(openings[openings.length / 2]) ^ 1);
            }
            try verifier.query(session, state, positions, openings) {}
            catch {
                return false;
            }
        }
        return verifier.verified(session);
    }

    /// @notice The state the stage gives for `part`, as `advance` would record it.
    function _nextState(uint256, uint256 phase, bytes memory state, bytes memory part)
        internal
        view
        returns (uint256, bytes memory)
    {
        ISp1Stage stage = phase == Sp1Phases.HEADER
            ? verifier.headerStage()
            : phase == Sp1Phases.GKR
                ? verifier.gkrStage()
                : phase == Sp1Phases.ZEROCHECK
                    ? verifier.zerocheckStage()
                    : phase == Sp1Phases.JAGGED ? verifier.jaggedStage() : verifier.basefoldStage();
        return stage.step(program, sha256(statement), state, part);
    }

    function test_unreachedStateIsRefused() public {
        uint256 session = verifier.open(program, statement);
        bytes32 key = keccak256(abi.encode(Sp1Phases.GKR, bytes("not reached")));
        vm.expectRevert(abi.encodeWithSelector(Sp1StepVerifier.StateNotReached.selector, session, key));
        verifier.advance(session, Sp1Phases.GKR, "not reached", _part("gkr-0"));
        key = keccak256(abi.encode(Sp1Phases.QUERIES, bytes("")));
        vm.expectRevert(abi.encodeWithSelector(Sp1StepVerifier.StateNotReached.selector, session, key));
        verifier.query(session, "", new uint256[](0), "");
    }

    function test_unknownSessionIsRefused() public {
        vm.expectRevert(abi.encodeWithSelector(Sp1StepVerifier.UnknownSession.selector, 7));
        verifier.advance(7, Sp1Phases.HEADER, "", _part("header"));
    }
}

/// @notice Sessions run at once: two sessions of one proof, interleaved transaction by transaction, each verify,
///         and the first to verify decides.
contract Sp1VerifierConcurrencyTest is Sp1VerifierHarness {
    function test_concurrentSessionsRunAndTheFirstToFinishDecides() public {
        FirstVerifiedDecides game = new FirstVerifiedDecides(verifier, program);
        uint256 a = game.openSession(statement);
        uint256 b = game.openSession(statement);
        bytes[] memory parts = _transcript();
        (uint256 phaseA, uint256 phaseB) = (Sp1Phases.HEADER, Sp1Phases.HEADER);
        (bytes memory stateA, bytes memory stateB) = ("", "");
        for (uint256 i = 0; i < parts.length; ++i) {
            (phaseA, stateA,) = _advance(a, phaseA, stateA, parts[i]);
            (phaseB, stateB,) = _advance(b, phaseB, stateB, parts[i]);
        }
        uint256 groups = _queryGroups();
        // Every query group but the last for both, then the last for b first.
        for (uint256 g = 0; g + 1 < groups; ++g) {
            (uint256[] memory positions, bytes memory openings) = _queryGroup(g);
            verifier.query(a, stateA, positions, openings);
            verifier.query(b, stateB, positions, openings);
        }
        (uint256[] memory lastPositions, bytes memory lastOpenings) = _queryGroup(groups - 1);
        vm.expectRevert(abi.encodeWithSelector(FirstVerifiedDecides.NotVerified.selector, a));
        game.decide(a);
        verifier.query(b, stateB, lastPositions, lastOpenings);
        assertTrue(verifier.verified(b));
        assertFalse(verifier.verified(a));
        game.decide(b);
        verifier.query(a, stateA, lastPositions, lastOpenings);
        assertTrue(verifier.verified(a), "the later session verifies too");
        vm.expectRevert(abi.encodeWithSelector(FirstVerifiedDecides.AlreadyDecided.selector, b));
        game.decide(a);
        assertEq(game.decidedBy(), b, "the first session to verify decided");
    }
}

/// @notice The on-chain verifier refuses what SP1's own verifier refuses: each altered proof in the fixtures, one
///         value changed, which SP1 refused when the fixtures were written.
contract Sp1VerifierMutationsTest is Sp1VerifierHarness {
    function test_proofsSp1RefusesAreRefused() public {
        string memory meta = _meta();
        string[] memory names = abi.decode(vm.parseJson(meta, ".mutations[*].name"), (string[]));
        assertGt(names.length, 0);
        for (uint256 m = 0; m < names.length; ++m) {
            string memory entry = string.concat(".mutations[", vm.toString(m), "]");
            assertFalse(vm.parseJsonBool(meta, string.concat(entry, ".sp1Accepts")), "SP1 refused it");
            string[] memory changed = vm.parseJsonStringArray(meta, string.concat(entry, ".parts"));
            uint256 session = verifier.open(program, statement);
            assertFalse(_runMutated(session, names[m], changed), string.concat("refused: ", names[m]));
        }
    }

    /// @notice Part `name`, the mutation's own copy where it changes that part.
    function _mutated(string memory mutation, string[] memory changed, string memory name)
        internal
        view
        returns (bytes memory)
    {
        for (uint256 i = 0; i < changed.length; ++i) {
            if (keccak256(bytes(changed[i])) == keccak256(bytes(name))) {
                return vm.readFileBinary(string.concat(DIR, "mutations/", mutation, "-", name, ".bin"));
            }
        }
        return _part(name);
    }

    function _runMutated(uint256 session, string memory mutation, string[] memory changed) internal returns (bool) {
        string[] memory names = _transcriptNames();
        uint256 phase = Sp1Phases.HEADER;
        bytes memory state;
        for (uint256 i = 0; i < names.length; ++i) {
            bytes memory part = _mutated(mutation, changed, names[i]);
            try this.advanceAndRead(session, phase, state, part) returns (uint256 p, bytes memory s) {
                (phase, state) = (p, s);
            } catch {
                return false;
            }
        }
        uint256 groups = _queryGroups();
        for (uint256 g = 0; g < groups; ++g) {
            (uint256[] memory positions,) = _queryGroup(g);
            bytes memory openings = _mutated(mutation, changed, string.concat("queries-", vm.toString(g)));
            try verifier.query(session, state, positions, openings) {}
            catch {
                return false;
            }
        }
        return verifier.verified(session);
    }

    /// @notice `advance`, returning the state the verifier's event names; external so a test can catch its revert.
    function advanceAndRead(uint256 session, uint256 phase, bytes memory state, bytes memory part)
        external
        returns (uint256 nextPhase, bytes memory nextState)
    {
        (nextPhase, nextState,) = _advance(session, phase, state, part);
    }

    /// @notice A griefer's header, an honest header with another main commitment and a proof of work ground for it,
    ///         starts a run the header's phase accepts. The honest proof's next part cannot continue it, and the
    ///         honest run in the same session goes on beside it and verifies.
    function test_griefersRunLeavesTheHonestRunToVerify() public {
        uint256 session = verifier.open(program, statement);
        (uint256 phase, bytes memory griefed,) = _advance(session, Sp1Phases.HEADER, "", _part("griefing-header"));
        assertEq(phase, Sp1Phases.GKR, "the header's phase took the griefer's part");
        bytes[] memory parts = _transcript();
        vm.expectRevert();
        verifier.advance(session, Sp1Phases.GKR, griefed, parts[1]);
        bytes memory state = _runTranscript(session, false);
        _runQueries(session, state, false);
        assertTrue(verifier.verified(session), "the honest run verified");
    }
}
