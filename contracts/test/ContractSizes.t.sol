// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {OperatorSchedule} from "../src/OperatorSchedule.sol";
import {PqVerifier} from "../src/PqVerifier.sol";
import {ReplayDispute} from "../src/ReplayDispute.sol";
import {ReplayDisputeExtension} from "../src/ReplayDisputeExtension.sol";
import {ReplayDisputeTakeOver} from "../src/ReplayDisputeTakeOver.sol";
import {StandbyCheck} from "../src/StandbyCheck.sol";
import {StandbyLineage} from "../src/StandbyLineage.sol";
import {Vault} from "../src/Vault.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {checkpointTerms} from "./helpers/CheckpointSigning.sol";
import {MAX_INITCODE, MAX_RUNTIME} from "./helpers/CodeLimits.sol";
import {GovernanceTest} from "./helpers/GovernanceTest.sol";
import {Vaults} from "./helpers/Vaults.sol";

/// These tests check that the vault, the operator schedule and the replay dispute game deploy within EIP-170's runtime
/// limit and EIP-3860's initcode limit, which Arbitrum enforces. The vault's initcode carries its checkpoint store's
/// creation code. The schedule's initcode carries its standby check's, which carries its lineage's. The game's initcode
/// carries its INIT hasher's and its proofs contract's.
contract ContractSizesTest is GovernanceTest {
    function test_theVaultFitsBothLimits() public {
        governance = _deployGovernance();
        // The fault proof, Availability, the price vote and the game, as the launch vault names them.
        address[] memory disputes = new address[](4);
        for (uint256 i; i < disputes.length; ++i) {
            disputes[i] = address(uint160(0x100 + i));
        }
        Vault.ExitTimes memory times = Vault.ExitTimes(EXIT_PERIOD, CLAIM_WINDOW, STALE_AFTER);
        bytes memory args = abi.encode(
            IERC20(address(1)),
            address(2),
            TEST_PQ_KEY,
            PqVerifier(address(3)),
            address(4),
            governance,
            multisig,
            times,
            checkpointTerms(),
            disputes
        );
        uint256 initcode = type(Vault).creationCode.length + args.length;
        assertLe(initcode, MAX_INITCODE, "EIP-3860");
        assertLe(type(CheckpointStore).creationCode.length, MAX_INITCODE, "the store's, which the vault creates");
        Vault vault = Vaults.deploy(
            IERC20(address(1)),
            vm.addr(1),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            checkpointTerms(),
            disputes
        );
        assertLe(address(vault).code.length, MAX_RUNTIME, "EIP-170");
        assertLe(address(vault.checkpointStore()).code.length, MAX_RUNTIME, "the store's");
    }

    /// @notice Checks the schedule's initcode with its constructor's arguments, and the creation code of the standby
    /// check and lineage that it creates. `Skip.t.sol` holds the schedule's runtime code to EIP-170
    /// (`test_TheScheduleFitsEip170`). `StandbyLineage.t.sol` holds the check's and the lineage's.
    function test_theScheduleFitsEip3860() public pure {
        OperatorSchedule.Liveness memory liveness = OperatorSchedule.Liveness(140, 40, 3, 200);
        bytes memory args = abi.encode(
            address(1),
            address(2),
            address(3),
            liveness,
            liveness,
            liveness,
            OperatorSchedule.TakeWindow(2, 2, 4),
            uint64(20),
            uint64(250)
        );
        assertLe(type(OperatorSchedule).creationCode.length + args.length, MAX_INITCODE, "EIP-3860");
        assertLe(
            type(StandbyCheck).creationCode.length, MAX_INITCODE, "the standby check's, which the schedule creates"
        );
        assertLe(type(StandbyLineage).creationCode.length, MAX_INITCODE, "the lineage's, which the check creates");
    }

    /// @notice The initcode of the game and of its two extensions. `ReplayDispute.t.sol` holds their runtime code to
    /// EIP-170 (`test_theGameAndEveryContractItRunsFitEip170`).
    function test_theReplayDisputeGameFitsEip3860() public pure {
        bytes memory takeOverArgs = abi.encode(address(1), address(2), address(3), bytes32(0), [1, 1, 1], 1);
        bytes memory extensionArgs =
            abi.encode(address(1), address(2), address(3), address(4), bytes32(0), [1, 1, 1], 1);
        bytes memory gameArgs = abi.encode(address(1), address(2), address(3), address(4), bytes32(0), [1, 1, 1], 1, 1);
        assertLe(type(ReplayDisputeTakeOver).creationCode.length + takeOverArgs.length, MAX_INITCODE, "EIP-3860");
        assertLe(type(ReplayDisputeExtension).creationCode.length + extensionArgs.length, MAX_INITCODE, "EIP-3860");
        assertLe(type(ReplayDispute).creationCode.length + gameArgs.length, MAX_INITCODE, "EIP-3860");
    }
}
