// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IPoseidon2} from "../../src/sp1/Challenger.sol";
import {Header} from "../../src/sp1/Header.sol";
import {ICompressConstraints} from "../../src/sp1/ICompressConstraints.sol";
import {ProofReader} from "../../src/sp1/ProofReader.sol";
import {Sp1GkrStage, Sp1HeaderStage, Sp1Stage, Sp1ZerocheckStage} from "../../src/sp1/Sp1Stages.sol";
import {ISp1Stage, Sp1Phases, Sp1StepVerifier} from "../../src/sp1/Sp1StepVerifier.sol";
import {CompressConstraints0} from "../../src/sp1/generated/CompressConstraints.sol";
import {CompressShape} from "../../src/sp1/generated/CompressShape.sol";
import {Sp1VerifierHarness} from "./Sp1Verifier.t.sol";

/// @notice The checks that hold a run together across its transactions, and the verifier's own refusals: each
///         reached through an honest run that a single changed value then leaves.
contract Sp1VerifierChecksTest is Sp1VerifierHarness {
    /// @notice A part that reads the public values or the chips' openings again must give what an earlier part
    ///         read; the honest part then still continues the run.
    function test_partsReadAgainHoldWhatEarlierPartsRead() public {
        uint256 session = verifier.open(program, statement);
        bytes[] memory parts = _transcript();
        uint256 gkr = vm.parseJsonUint(_meta(), ".gkrParts");
        uint256 phase = Sp1Phases.HEADER;
        bytes memory state;
        for (uint256 i = 0; i <= gkr; ++i) {
            (phase, state,) = _advance(session, phase, state, parts[i]);
        }
        // The zerocheck part opens with the public values, then the GKR proof's evaluations of every chip.
        bytes memory zerocheck = parts[1 + gkr];
        vm.expectRevert(Sp1Stage.PublicValuesMismatch.selector);
        verifier.advance(session, phase, state, _flipped(zerocheck, 2));
        vm.expectRevert(Sp1Stage.OpeningsMismatch.selector);
        verifier.advance(session, phase, state, _flipped(zerocheck, _firstGkrEvaluation(zerocheck)));
        (phase, state,) = _advance(session, phase, state, zerocheck);
        // The jagged part opens with the zerocheck's opened values.
        bytes memory jagged = parts[2 + gkr];
        vm.expectRevert(Sp1Stage.OpeningsMismatch.selector);
        verifier.advance(session, phase, state, _flipped(jagged, _firstOpenedValue(jagged)));
        // An extension element's coefficient at the modulus is refused as it is read.
        vm.expectRevert(ProofReader.NotCanonical.selector);
        verifier.advance(session, phase, state, _withModulus(jagged, _firstOpenedValue(jagged)));
        (phase,,) = _advance(session, phase, state, jagged);
        assertEq(phase, Sp1Phases.BASEFOLD, "the honest parts continued the run");
    }

    /// @notice A session opened for a program the release record names, but whose proof is another program's, is
    ///         refused at the header: by the program's 31-bit words, and by its top byte, which must be zero.
    function test_aProofOfAnotherProgramIsRefused() public {
        bytes memory header = _part("header");
        bytes32[2] memory others = [bytes32(uint256(program) ^ 1), bytes32(uint256(program) | (1 << 250))];
        for (uint256 i = 0; i < others.length; ++i) {
            programs.record(release, others[i]);
            uint256 session = verifier.open(others[i], statement);
            vm.expectRevert(Header.ProgramMismatch.selector);
            verifier.advance(session, Sp1Phases.HEADER, "", header);
        }
    }

    /// @notice The reader refuses a part cut short, a part with a byte past its end, and an element at the modulus,
    ///         a base element and a digest's.
    function test_malformedPartsAreRefused() public {
        uint256 session = verifier.open(program, statement);
        bytes memory header = _part("header");
        bytes memory short = new bytes(header.length - 1);
        for (uint256 i = 0; i < short.length; ++i) {
            short[i] = header[i];
        }
        vm.expectRevert(ProofReader.Truncated.selector);
        verifier.advance(session, Sp1Phases.HEADER, "", short);
        vm.expectRevert(ProofReader.TrailingBytes.selector);
        verifier.advance(session, Sp1Phases.HEADER, "", bytes.concat(header, hex"00"));
        // The header opens with the key's preprocessed commitment, its first element in the word's last four bytes,
        // then the key's first base element.
        vm.expectRevert(ProofReader.NotCanonical.selector);
        verifier.advance(session, Sp1Phases.HEADER, "", _withModulus(header, 28));
        vm.expectRevert(ProofReader.NotCanonical.selector);
        verifier.advance(session, Sp1Phases.HEADER, "", _withModulus(header, 32));
    }

    /// @notice Each position counts once, whatever the order and however often it is sent; a position past the
    ///         queries is refused and leaves the progress as it was; the session verifies with its last position.
    function test_queriesCountOncePerPositionInAnyOrder() public {
        uint256 session = verifier.open(program, statement);
        bytes memory state = _runTranscript(session, false);
        bytes32 key = keccak256(abi.encode(Sp1Phases.QUERIES, state));
        (uint256[] memory first, bytes memory firstOpenings) = _queryGroup(0);
        verifier.query(session, state, first, firstOpenings);
        verifier.query(session, state, first, firstOpenings);
        verifier.query(session, state, new uint256[](0), "");
        uint256 bits;
        for (uint256 i = 0; i < first.length; ++i) {
            bits |= 1 << first[i];
        }
        assertEq(verifier.queriesChecked(session, key), bits, "each position once");
        uint256[] memory past = new uint256[](1);
        past[0] = verifier.NUM_QUERIES();
        vm.expectRevert(abi.encodeWithSelector(Sp1StepVerifier.QueryPosition.selector, past[0]));
        verifier.query(session, state, past, firstOpenings);
        assertEq(verifier.queriesChecked(session, key), bits, "a refused call leaves the progress");
        // The other groups from the last back.
        for (uint256 g = _queryGroups() - 1; g >= 1; --g) {
            assertFalse(verifier.verified(session), "unverified until the last position");
            (uint256[] memory positions, bytes memory openings) = _queryGroup(g);
            verifier.query(session, state, positions, openings);
        }
        assertTrue(verifier.verified(session));
        vm.prank(address(0xbeef));
        assertFalse(verifier.verified(session), "only the session's opener reads its verdict");
    }

    /// @notice A complete transcript has no next part.
    function test_aCompleteTranscriptTakesNoPart() public {
        uint256 session = verifier.open(program, statement);
        bytes memory state = _runTranscript(session, false);
        vm.expectRevert(abi.encodeWithSelector(Sp1StepVerifier.WrongPhase.selector, Sp1Phases.QUERIES));
        verifier.advance(session, Sp1Phases.QUERIES, state, "");
    }

    /// @notice The GKR proof has one layer fewer than `MAX_LOG_ROW_COUNT`, the trace point's dimension, no more and no
    ///         fewer.
    function test_theGkrProofsLayersAreHeldToTheTrace() public {
        uint256 session = verifier.open(program, statement);
        bytes memory header = _part("header");
        // The header part ends with the 16-bit count of the GKR proof's layers.
        bytes memory more = bytes.concat(header);
        more[more.length - 1] = bytes1(uint8(more[more.length - 1]) + 1);
        vm.expectRevert(Sp1HeaderStage.InvalidRounds.selector);
        verifier.advance(session, Sp1Phases.HEADER, "", more);
        (uint256 phase, bytes memory state,) = _advance(session, Sp1Phases.HEADER, "", header);
        // A GKR part opens with the 8-bit count of the layers it holds, here one more than the whole proof has.
        bytes memory past = bytes.concat(_part("gkr-0"));
        past[0] = bytes1(uint8(CompressShape.MAX_LOG_ROW_COUNT));
        vm.expectRevert(Sp1GkrStage.TooManyRounds.selector);
        verifier.advance(session, phase, state, past);
    }

    /// @notice The header's stage starts only from the genesis state, which the verifier alone passes it.
    function test_theHeaderStageStartsOnlyFromGenesis() public {
        ISp1Stage header = verifier.headerStage();
        (bytes32 digest, bytes memory part) = (sha256(statement), _part("header"));
        vm.expectRevert(Sp1Stage.NotGenesis.selector);
        header.step(program, digest, hex"00", part);
    }

    /// @notice The verifier takes only stages with code, and the zerocheck's stage every evaluator. Each
    ///         deployment runs in a call of its own, whose revert the test reads.
    function test_deploymentTakesEveryStageAndEvaluator() public {
        IPoseidon2 hasher = Sp1Stage(address(verifier.headerStage())).hasher();
        ICompressConstraints[] memory one = new ICompressConstraints[](1);
        one[0] = new CompressConstraints0();
        try this.deployZerocheckStage(hasher, one) {
            revert("a zerocheck stage with one evaluator deployed");
        } catch (bytes memory err) {
            assertEq(err, abi.encodeWithSelector(Sp1ZerocheckStage.EvaluatorCount.selector, 1));
        }
        address none = address(0xdead);
        ISp1Stage[5] memory stages = [
            verifier.headerStage(),
            verifier.gkrStage(),
            verifier.zerocheckStage(),
            verifier.jaggedStage(),
            ISp1Stage(none)
        ];
        try this.deployVerifier(stages) {
            revert("a verifier with a stage of no code deployed");
        } catch (bytes memory err) {
            assertEq(err, abi.encodeWithSelector(Sp1StepVerifier.NoCode.selector, none));
        }
    }

    function deployZerocheckStage(IPoseidon2 hasher, ICompressConstraints[] memory evaluators)
        external
        returns (address)
    {
        return address(new Sp1ZerocheckStage(hasher, evaluators));
    }

    function deployVerifier(ISp1Stage[5] memory stages) external returns (address) {
        return address(new Sp1StepVerifier(programs, stages, verifier.queryStage()));
    }

    /// @notice `part` with the least significant bit of the 32-bit word at `offset` flipped: a field element that
    ///         stays canonical.
    function _flipped(bytes memory part, uint256 offset) internal pure returns (bytes memory changed) {
        changed = bytes.concat(part);
        changed[offset + 3] = bytes1(uint8(changed[offset + 3]) ^ 1);
    }

    /// @notice `part` with the 32-bit word at `offset` set to the field's modulus, 0x7f000001.
    function _withModulus(bytes memory part, uint256 offset) internal pure returns (bytes memory changed) {
        changed = bytes.concat(part);
        changed[offset] = 0x7f;
        changed[offset + 1] = 0x00;
        changed[offset + 2] = 0x00;
        changed[offset + 3] = 0x01;
    }

    function _u32(bytes memory b, uint256 offset) internal pure returns (uint256 x) {
        for (uint256 i = 0; i < 4; ++i) {
            x = (x << 8) | uint8(b[offset + i]);
        }
    }

    /// @notice The offset of the first chip's first GKR evaluation in a zerocheck part: past the 16-bit count of
    ///         public values and them, the chip's name, its flag and, when set, its preprocessed evaluations' count.
    function _firstGkrEvaluation(bytes memory part) internal pure returns (uint256 offset) {
        offset = 2 + 4 * ((uint256(uint8(part[0])) << 8) | uint8(part[1]));
        offset += 1 + uint8(part[offset]);
        bool preprocessed = part[offset] != 0;
        offset += 1;
        if (preprocessed && _u32(part, offset) > 0) return offset + 4;
        if (preprocessed) offset += 4;
        require(_u32(part, offset) > 0, "the first chip has main evaluations");
        offset += 4;
    }

    /// @notice The offset of the first chip's first opened value in a jagged part: its preprocessed values, or past
    ///         their empty count, its main values.
    function _firstOpenedValue(bytes memory part) internal pure returns (uint256) {
        if (_u32(part, 0) > 0) return 4;
        require(_u32(part, 4) > 0, "the first chip has main values");
        return 8;
    }
}
