// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {TimelockController} from "@openzeppelin-contracts/governance/TimelockController.sol";

import {CheckpointStore} from "../../src/CheckpointStore.sol";
import {ExitVerifier} from "../../src/ExitVerifier.sol";
import {PqVerifier} from "../../src/PqVerifier.sol";
import {Vault} from "../../src/Vault.sol";
import {VM} from "../mocks/MockPqVerifier.sol";

// Where the tests put the exit verifier's blueprint, by a cheatcode, so a vault's deployment makes no other call that
// an armed expectation could meet.
address constant EXIT_VERIFIER_BLUEPRINT = address(uint160(uint256(keccak256("exit verifier blueprint"))));

/// @notice Vaults as the tests deploy them, from the exit verifier's blueprint as the deploy runbook deploys it.
library Vaults {
    /// @notice A vault with these constructor arguments, created with the exit verifier's blueprint.
    function deploy(
        IERC20 usdc,
        address signer,
        bytes32 signerPq,
        PqVerifier pqVerifier,
        TimelockController governance,
        address guardian,
        uint64 exitPeriod,
        uint64 claimWindow,
        uint64 staleAfter,
        CheckpointStore.Terms memory terms,
        address[] memory disputeContracts
    ) internal returns (Vault) {
        Vault.ExitTimes memory times = Vault.ExitTimes(exitPeriod, claimWindow, staleAfter);
        return _deploy(usdc, signer, signerPq, pqVerifier, governance, guardian, times, terms, disputeContracts);
    }

    /// @notice The exit verifier's blueprint, put in place once: the byte 0xfe, then `ExitVerifier`'s creation code.
    function exitVerifierBlueprint() internal returns (address) {
        if (EXIT_VERIFIER_BLUEPRINT.code.length == 0) {
            VM.etch(EXIT_VERIFIER_BLUEPRINT, bytes.concat(hex"fe", type(ExitVerifier).creationCode));
        }
        return EXIT_VERIFIER_BLUEPRINT;
    }

    /// @dev `deploy`'s vault, apart from it so that the arguments `new Vault` encodes fit the legacy pipeline's stack.
    function _deploy(
        IERC20 usdc,
        address signer,
        bytes32 signerPq,
        PqVerifier pqVerifier,
        TimelockController governance,
        address guardian,
        Vault.ExitTimes memory times,
        CheckpointStore.Terms memory terms,
        address[] memory disputeContracts
    ) private returns (Vault) {
        address blueprint = exitVerifierBlueprint();
        return
            new Vault(
                usdc, signer, signerPq, pqVerifier, blueprint, governance, guardian, times, terms, disputeContracts
            );
    }
}
