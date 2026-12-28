// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Script, console} from "forge-std/Script.sol";
import {Vm} from "forge-std/Vm.sol";

import {IPoseidon2} from "../src/sp1/Challenger.sol";
import {ICompressConstraints} from "../src/sp1/ICompressConstraints.sol";
import {
    Sp1BasefoldStage,
    Sp1GkrStage,
    Sp1HeaderStage,
    Sp1JaggedStage,
    Sp1QueryStage,
    Sp1ZerocheckStage
} from "../src/sp1/Sp1Stages.sol";
import {ISp1QueryStage, ISp1Stage, Sp1Phases, Sp1StepVerifier} from "../src/sp1/Sp1StepVerifier.sol";
import {CompressConstraints0, CompressConstraints1} from "../src/sp1/generated/CompressConstraints.sol";
import {FirstVerifiedDecides} from "../test/mocks/FirstVerifiedDecides.sol";
import {ReleaseProgramsRecord} from "../test/mocks/ReleaseProgramsRecord.sol";

/// @notice The verifier's development scenario on a local chain (`scripts/dev-stark-verifier.sh`): deploys the
///         verifier, records the fixture's program for its statement's release, opens two sessions of the fixture's
///         proof through a stand-in for the dispute game, runs both at once, a transaction each part, and lets the
///         second session finish first and decide. It logs the addresses and sessions it made for the shell's checks.
contract Sp1VerifierScenario is Script {
    string internal constant DIR = "test/fixtures/sp1/proof/";
    string internal meta;

    function run() external {
        meta = vm.readFile(string.concat(DIR, "meta.json"));
        bytes memory statement = vm.parseJsonBytes(meta, ".statement");
        bytes32 program = vm.parseJsonBytes32(meta, ".program");
        bytes32 release;
        assembly ("memory-safe") {
            release := mload(add(statement, 128))
        }

        vm.startBroadcast();
        IPoseidon2 hasher = IPoseidon2(vm.deployCode("Poseidon2KoalaBear.sol:Poseidon2KoalaBear"));
        ICompressConstraints[] memory evaluators = new ICompressConstraints[](2);
        evaluators[0] = new CompressConstraints0();
        evaluators[1] = new CompressConstraints1();
        ISp1Stage[5] memory stages = [
            ISp1Stage(address(new Sp1HeaderStage(hasher))),
            ISp1Stage(address(new Sp1GkrStage(hasher))),
            ISp1Stage(address(new Sp1ZerocheckStage(hasher, evaluators))),
            ISp1Stage(address(new Sp1JaggedStage(hasher))),
            ISp1Stage(address(new Sp1BasefoldStage(hasher)))
        ];
        ReleaseProgramsRecord programs = new ReleaseProgramsRecord();
        Sp1StepVerifier verifier =
            new Sp1StepVerifier(programs, stages, ISp1QueryStage(address(new Sp1QueryStage(hasher))));
        programs.record(release, program);
        FirstVerifiedDecides game = new FirstVerifiedDecides(verifier, program);
        uint256 a = game.openSession(statement);
        uint256 b = game.openSession(statement);

        bytes[] memory parts = _transcript();
        (uint256 phaseA, uint256 phaseB) = (Sp1Phases.HEADER, Sp1Phases.HEADER);
        (bytes memory stateA, bytes memory stateB) = ("", "");
        for (uint256 i = 0; i < parts.length; ++i) {
            (phaseA, stateA) = _advance(verifier, a, phaseA, stateA, parts[i]);
            (phaseB, stateB) = _advance(verifier, b, phaseB, stateB, parts[i]);
        }
        uint256 groups = abi.decode(vm.parseJson(meta, ".queryPositions"), (uint256[][])).length;
        for (uint256 g = 0; g < groups; ++g) {
            (uint256[] memory positions, bytes memory openings) = _queryGroup(g);
            // The second session checks its last queries first, and so verifies first.
            if (g + 1 < groups) verifier.query(a, stateA, positions, openings);
            verifier.query(b, stateB, positions, openings);
        }
        game.decide(b);
        (uint256[] memory lastPositions, bytes memory lastOpenings) = _queryGroup(groups - 1);
        verifier.query(a, stateA, lastPositions, lastOpenings);
        vm.stopBroadcast();

        (,,, bool verifiedA) = verifier.sessions(a);
        (,,, bool verifiedB) = verifier.sessions(b);
        require(verifiedA && verifiedB, "both sessions verify");
        require(game.decidedBy() == b, "the first session to verify decided");
        console.log("transcript parts", parts.length, "query groups", groups);
        console.log("verifier", address(verifier));
        console.log("game", address(game));
        console.log("sessions", a, b);
    }

    function _part(string memory name) internal view returns (bytes memory) {
        return vm.readFileBinary(string.concat(DIR, name, ".bin"));
    }

    function _transcript() internal view returns (bytes[] memory parts) {
        uint256 gkr = vm.parseJsonUint(meta, ".gkrParts");
        parts = new bytes[](4 + gkr);
        parts[0] = _part("header");
        for (uint256 i = 0; i < gkr; ++i) {
            parts[1 + i] = _part(string.concat("gkr-", vm.toString(i)));
        }
        parts[1 + gkr] = _part("zerocheck");
        parts[2 + gkr] = _part("jagged");
        parts[3 + gkr] = _part("basefold");
    }

    function _queryGroup(uint256 g) internal view returns (uint256[] memory positions, bytes memory openings) {
        positions = vm.parseJsonUintArray(meta, string.concat(".queryPositions[", vm.toString(g), "]"));
        openings = _part(string.concat("queries-", vm.toString(g)));
    }

    /// @notice Advances a session by one part, taking the next state from the verifier's event.
    function _advance(Sp1StepVerifier verifier, uint256 session, uint256 phase, bytes memory state, bytes memory part)
        internal
        returns (uint256 nextPhase, bytes memory nextState)
    {
        vm.recordLogs();
        verifier.advance(session, phase, state, part);
        Vm.Log[] memory logs = vm.getRecordedLogs();
        for (uint256 i = 0; i < logs.length; ++i) {
            if (logs[i].topics[0] == Sp1StepVerifier.Advanced.selector) {
                (nextPhase, nextState) = abi.decode(logs[i].data, (uint256, bytes));
            }
        }
    }
}
