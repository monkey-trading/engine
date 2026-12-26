// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";

import {ExitVerifier} from "../src/ExitVerifier.sol";
import {EXIT_VERIFIER_BLUEPRINT_CODEHASH} from "../src/Vault.sol";

/// The hash the vault pins its exit verifier's blueprint by is the build's: the byte 0xfe, then `ExitVerifier`'s
/// creation code. The creation code carries its metadata, so an edit to `ExitVerifier.sol` or `StateTree.sol`, comments
/// included, changes the hash, and so does a change to the compiler, its settings or the remappings.
contract ExitVerifierBlueprintTest is Test {
    function test_theVaultPinsTheBuildsExitVerifierBlueprint() public pure {
        assertEq(
            EXIT_VERIFIER_BLUEPRINT_CODEHASH,
            keccak256(bytes.concat(hex"fe", type(ExitVerifier).creationCode)),
            "EXIT_VERIFIER_BLUEPRINT_CODEHASH in src/Vault.sol is not the build's"
        );
    }
}
