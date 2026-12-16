// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {OperatorRegistry} from "../../src/OperatorRegistry.sol";
import {OperatorSchedule} from "../../src/OperatorSchedule.sol";
import {Staking} from "../../src/Staking.sol";
import {DisputeVaultStandIn} from "../mocks/DisputeVaultStandIn.sol";
import {TestDispute} from "../mocks/TestDispute.sol";
import {RegistryTest} from "./RegistryTest.sol";

/// @notice The registry and its staking contract following a stand-in vault that names two test dispute
/// contracts: `votes`, which reserves and slashes as a vote would, and `faults`, which slashes self-bonds.
abstract contract SlashingTest is RegistryTest {
    DisputeVaultStandIn internal standIn;
    TestDispute internal votes;
    TestDispute internal faults;
    address internal recipient = makeAddr("recipient");

    function _deploySlashing() internal {
        _deployRegistry();
        standIn = new DisputeVaultStandIn(makeAddr("stand-in signer"), vault.pqVerifier());
        _govern(
            address(registry),
            abi.encodeCall(OperatorRegistry.setCustody, (address(standIn), OperatorSchedule(address(0))))
        );
        votes = new TestDispute(staking);
        faults = new TestDispute(staking);
        standIn.name(address(votes), true);
        standIn.name(address(faults), true);
    }

    /// @dev Every MONKEY base unit `account` has at stake: its stake and its pending unstake.
    function _slashable(address account) internal view returns (uint256) {
        (uint256 pending,) = staking.unstakes(account);
        return staking.stakes(account) + pending;
    }

    function _startUnstake(address account, uint256 amount) internal {
        vm.prank(account);
        staking.startUnstake(amount);
    }
}
