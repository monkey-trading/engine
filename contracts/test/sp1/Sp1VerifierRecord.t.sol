// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ReleasePrograms} from "../../src/ReleasePrograms.sol";
import {ISp1QueryStage, ISp1Stage, Sp1StepVerifier} from "../../src/sp1/Sp1StepVerifier.sol";
import {Sp1VerifierHarness} from "./Sp1Verifier.t.sol";

/// @notice The verifier opens sessions against the real release record, not the test's stand-in, so the interface the
///         verifier calls and the record the registry deploys are held together.
contract Sp1VerifierRecordTest is Sp1VerifierHarness {
    address internal governance = makeAddr("governance");

    function test_aSessionOpensForTheProgramTheRealRecordNamesForTheRelease() public {
        ReleasePrograms record = new ReleasePrograms(governance);
        Sp1StepVerifier real = new Sp1StepVerifier(
            record,
            [
                ISp1Stage(address(verifier.headerStage())),
                verifier.gkrStage(),
                verifier.zerocheckStage(),
                verifier.jaggedStage(),
                verifier.basefoldStage()
            ],
            ISp1QueryStage(address(verifier.queryStage()))
        );
        bytes memory launchDigest = new bytes(48);
        bytes32 config = keccak256("config");
        bytes32 named = keccak256(abi.encodePacked(launchDigest, config));
        // The statement's release is its fourth word.
        bytes memory forRelease = statement;
        for (uint256 i; i < 32; ++i) {
            forRelease[96 + i] = named[i];
        }
        vm.expectRevert(abi.encodeWithSelector(Sp1StepVerifier.UnregisteredProgram.selector, named, program));
        real.open(program, forRelease);
        vm.prank(governance);
        record.recordProgram(launchDigest, config, program);
        assertEq(real.open(program, forRelease), 1);
        vm.expectRevert(
            abi.encodeWithSelector(Sp1StepVerifier.UnregisteredProgram.selector, named, bytes32(uint256(1)))
        );
        real.open(bytes32(uint256(1)), forRelease);
    }
}
