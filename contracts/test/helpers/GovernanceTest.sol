// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";
import {TimelockController} from "@openzeppelin-contracts/governance/TimelockController.sol";

abstract contract GovernanceTest is Test {
    TimelockController internal governance;
    address internal multisig = makeAddr("deployment multisig");
    uint256 internal constant GOVERNANCE_DELAY = 2 days;
    /// @notice Exit timings long enough that suites about other behaviour never reach them.
    uint64 internal constant EXIT_PERIOD = 365 days;
    uint64 internal constant CLAIM_WINDOW = 30 days;
    uint64 internal constant STALE_AFTER = 365 days;
    /// @notice An emission schedule starting at the Unix epoch, so suites about other behaviour claim
    /// MONKEY within what the minter has released.
    uint256 internal constant EMISSIONS_START = 0;
    uint256 private operationCount;

    function _deployGovernance() internal returns (TimelockController) {
        address[] memory proposers = new address[](1);
        proposers[0] = multisig;
        address[] memory executors = new address[](1);
        executors[0] = address(0);
        return new TimelockController(GOVERNANCE_DELAY, proposers, executors, address(0));
    }

    function _govern(address target, bytes memory data) internal {
        bytes32 salt = bytes32(operationCount++);
        uint256 delay = governance.getMinDelay();
        vm.prank(multisig);
        governance.schedule(target, 0, data, bytes32(0), salt, delay);
        vm.warp(block.timestamp + delay);
        governance.execute(target, 0, data, bytes32(0), salt);
    }

    /// @dev Schedules the calls as one timelock batch now, for `_executeBatch` once the delay has passed.
    function _scheduleBatch(address[] memory targets, bytes[] memory payloads) internal returns (bytes32 salt) {
        salt = bytes32(operationCount++);
        uint256 delay = governance.getMinDelay();
        vm.prank(multisig);
        governance.scheduleBatch(targets, new uint256[](targets.length), payloads, bytes32(0), salt, delay);
    }

    function _executeBatch(address[] memory targets, bytes[] memory payloads, bytes32 salt) internal {
        governance.executeBatch(targets, new uint256[](targets.length), payloads, bytes32(0), salt);
    }
}
