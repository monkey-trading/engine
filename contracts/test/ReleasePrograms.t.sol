// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Vm} from "forge-std/Vm.sol";

import {OperatorRegistry} from "../src/OperatorRegistry.sol";
import {ReleasePrograms} from "../src/ReleasePrograms.sol";
import {RegistryTest} from "./helpers/RegistryTest.sol";

/// @notice Each release's replay dispute guest: the registry deploys the record under its timelock, which records a
/// release's program once, beside the release's approval in one batch, and never changes it.
contract ReleaseProgramsTest is RegistryTest {
    ReleasePrograms internal programs;
    address internal candidate = makeAddr("candidate");
    bytes internal launchDigest = abi.encodePacked(bytes32(uint256(1)), bytes16(uint128(2)));
    bytes32 internal constant PROGRAM = keccak256("guest program");

    event ReleaseProgramRecorded(bytes32 indexed release, bytes32 program, bytes launchDigest, bytes32 configHash);

    function setUp() public {
        _deployRegistry();
        programs = registry.releasePrograms();
    }

    function test_TheRegistryDeploysTheRecordUnderItsTimelock() public view {
        assertEq(programs.governance(), address(governance));
        assertEq(programs.programOf(_release(CONFIG)), bytes32(0), "no release has a program until one is recorded");
    }

    function test_TheTimelockRecordsAReleasesProgramInTheBatchThatApprovesIt() public {
        bytes32 release = _release(CONFIG);
        address[] memory targets = new address[](2);
        bytes[] memory payloads = new bytes[](2);
        (targets[0], targets[1]) = (address(registry), address(programs));
        payloads[0] = abi.encodeCall(OperatorRegistry.setReleaseApproval, (candidate, launchDigest, CONFIG, true));
        payloads[1] = abi.encodeCall(ReleasePrograms.recordProgram, (launchDigest, CONFIG, PROGRAM));
        bytes32 salt = _scheduleBatch(targets, payloads);
        vm.warp(block.timestamp + governance.getMinDelay());
        vm.expectEmit(address(programs));
        emit ReleaseProgramRecorded(release, PROGRAM, launchDigest, CONFIG);
        _executeBatch(targets, payloads, salt);
        assertTrue(registry.releaseApproved(keccak256(abi.encode(candidate, release))));
        assertEq(programs.programOf(release), PROGRAM);
    }

    function test_AReleasesProgramNeverChanges() public {
        _govern(address(programs), abi.encodeCall(ReleasePrograms.recordProgram, (launchDigest, CONFIG, PROGRAM)));
        bytes32 later = keccak256("another guest");
        vm.prank(address(governance));
        vm.expectRevert(abi.encodeWithSelector(ReleasePrograms.ProgramRecorded.selector, PROGRAM));
        programs.recordProgram(launchDigest, CONFIG, later);
        assertEq(programs.programOf(_release(CONFIG)), PROGRAM);
    }

    function test_RecordingAReleasesOwnProgramAgainChangesNothing() public {
        _govern(address(programs), abi.encodeCall(ReleasePrograms.recordProgram, (launchDigest, CONFIG, PROGRAM)));
        vm.recordLogs();
        _govern(address(programs), abi.encodeCall(ReleasePrograms.recordProgram, (launchDigest, CONFIG, PROGRAM)));
        Vm.Log[] memory logs = vm.getRecordedLogs();
        for (uint256 i; i < logs.length; ++i) {
            assertTrue(logs[i].emitter != address(programs), "a second record of the same program emits nothing");
        }
        assertEq(programs.programOf(_release(CONFIG)), PROGRAM);
    }

    function test_EachReleaseKeepsItsOwnProgram() public {
        bytes32 otherConfig = keccak256("upgraded config");
        bytes32 upgraded = keccak256("upgraded guest");
        _govern(address(programs), abi.encodeCall(ReleasePrograms.recordProgram, (launchDigest, CONFIG, PROGRAM)));
        _govern(address(programs), abi.encodeCall(ReleasePrograms.recordProgram, (launchDigest, otherConfig, upgraded)));
        assertEq(programs.programOf(_release(CONFIG)), PROGRAM, "the earlier release proves under its own guest");
        assertEq(programs.programOf(_release(otherConfig)), upgraded);
    }

    function test_OnlyTheTimelockRecords() public {
        vm.prank(multisig);
        vm.expectRevert(ReleasePrograms.UnauthorizedGovernance.selector);
        programs.recordProgram(launchDigest, CONFIG, PROGRAM);
        vm.prank(candidate);
        vm.expectRevert(ReleasePrograms.UnauthorizedGovernance.selector);
        programs.recordProgram(launchDigest, CONFIG, PROGRAM);
    }

    function test_AZeroProgramOrAMeasurementOfAnotherLengthIsRefused() public {
        vm.startPrank(address(governance));
        vm.expectRevert(ReleasePrograms.ZeroProgram.selector);
        programs.recordProgram(launchDigest, CONFIG, bytes32(0));
        vm.expectRevert(ReleasePrograms.InvalidLaunchDigest.selector);
        programs.recordProgram(new bytes(47), CONFIG, PROGRAM);
        vm.expectRevert(ReleasePrograms.InvalidLaunchDigest.selector);
        programs.recordProgram(new bytes(49), CONFIG, PROGRAM);
        vm.stopPrank();
    }

    function test_TheRecordRefusesNoTimelock() public {
        vm.expectRevert(ReleasePrograms.ZeroAddress.selector);
        new ReleasePrograms(address(0));
    }

    function testFuzz_ARecordIsKeyedByTheVaultsNameForTheRelease(bytes32 head, bytes16 tail, bytes32 config) public {
        bytes memory digest = abi.encodePacked(head, tail);
        vm.prank(address(governance));
        programs.recordProgram(digest, config, PROGRAM);
        assertEq(programs.programOf(keccak256(abi.encodePacked(digest, config))), PROGRAM);
    }

    function _release(bytes32 config) internal view returns (bytes32) {
        return keccak256(abi.encodePacked(launchDigest, config));
    }
}
