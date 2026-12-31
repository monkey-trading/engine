// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {PqVerifier} from "../src/PqVerifier.sol";
import {ReplayDispute} from "../src/ReplayDispute.sol";
import {ReplayDisputeExtension} from "../src/ReplayDisputeExtension.sol";
import {ReplayDisputeTakeOver} from "../src/ReplayDisputeTakeOver.sol";
import {Vault} from "../src/Vault.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {checkpointTerms} from "./helpers/CheckpointSigning.sol";
import {MAX_INITCODE, MAX_RUNTIME} from "./helpers/CodeLimits.sol";
import {GovernanceTest} from "./helpers/GovernanceTest.sol";
import {Vaults} from "./helpers/Vaults.sol";

/// The vault and the replay dispute game deploy within EIP-170's runtime limit and EIP-3860's initcode limit, which
/// Arbitrum enforces: the vault's initcode carries its checkpoint store's creation code, and the game's its INIT hasher's
/// and its proofs contract's.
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
