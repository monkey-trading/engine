// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Vm} from "forge-std/Vm.sol";

import {MlDsa65Harness} from "./helpers/MlDsa65Harness.sol";

/// @notice The key store's validating path: each key's blob is its canonical expansion, stored once under
///         keccak256 of the key, by anyone.
contract PqKeyStoreTest is MlDsa65Harness {
    event KeyDeployed(bytes32 indexed keyId, address half0, address half1, bytes32 codeHash0, bytes32 codeHash1);

    error BadHelper();
    error BadPublicKeyLength();

    /// @notice A key of the right length expands to the code the Rust expansion gives, recorded under its id
    ///         with both halves' code hashes (`MlDsa65Harness.handle`, which the differential suites run on every
    ///         key), and each half's code is STOP and its expansion. Eight keys fit one test's gas.
    function test_eachKeyStoresItsCanonicalExpansionUnderItsId() public {
        uint256 stored;
        for (uint256 i = 0; i < keys.length && stored < 8; i++) {
            if (handle(i).length == 0) continue;
            (address half0, address half1) = keyStore.halves(keccak256(keys[i].pk));
            assertEq(half0.codehash, keys[i].codeHash0);
            assertEq(half1.codehash, keys[i].codeHash1);
            (bytes memory h0, bytes memory h1) = keyStore.expand(keys[i].pk);
            assertEq(half0.code, bytes.concat(hex"00", h0), "half 0 is STOP and the expansion");
            assertEq(half1.code, bytes.concat(hex"00", h1), "half 1 is STOP and the expansion");
            stored++;
        }
        assertEq(stored, 8);
    }

    function test_deployingEmitsTheBlobAndAnyoneMayDeploy() public {
        bytes memory pk = keys[firstExpandable()].pk;
        vm.recordLogs();
        vm.prank(makeAddr("anyone"));
        bytes32 id = keyStore.deploy(pk);
        (address half0, address half1, bytes32 codeHash0, bytes32 codeHash1) = keyStore.blobs(id);
        Vm.Log[] memory logs = vm.getRecordedLogs();
        assertEq(logs.length, 1);
        assertEq(logs[0].topics[0], KeyDeployed.selector);
        assertEq(logs[0].topics[1], keccak256(pk));
        assertEq(logs[0].data, abi.encode(half0, half1, codeHash0, codeHash1));
        assertEq(codeHash0, half0.codehash);
        assertEq(codeHash1, half1.codehash);
    }

    /// @notice A key already stored keeps its blob: a second deploy returns its id, deploys nothing and emits
    ///         nothing.
    function test_aSecondDeployOfAKeyWritesNothing() public {
        bytes memory pk = keys[firstExpandable()].pk;
        bytes32 id = keyStore.deploy(pk);
        (address half0, address half1) = keyStore.halves(id);
        uint64 nonce = vm.getNonce(address(keyStore));
        vm.recordLogs();
        uint256 before = gasleft();
        assertEq(keyStore.deploy(pk), id);
        assertLt(before - gasleft(), 100_000, "no expansion runs");
        assertEq(vm.getRecordedLogs().length, 0);
        assertEq(vm.getNonce(address(keyStore)), nonce, "no half is deployed");
        (address again0, address again1) = keyStore.halves(id);
        assertEq(again0, half0);
        assertEq(again1, half1);
    }

    function test_aKeyOfAnyOtherLengthIsRefused() public {
        bytes memory pk = keys[firstExpandable()].pk;
        uint256[4] memory lengths = [uint256(0), 1951, 1953, 3904];
        for (uint256 i = 0; i < lengths.length; i++) {
            bytes memory wrong = new bytes(lengths[i]);
            for (uint256 j = 0; j < wrong.length; j++) {
                wrong[j] = pk[j % pk.length];
            }
            vm.expectRevert(BadPublicKeyLength.selector);
            keyStore.deploy(wrong);
        }
    }

    function test_anUnknownKeyHasNoHalves() public view {
        (address half0, address half1) = keyStore.halves(keccak256("no such key"));
        assertEq(half0, address(0));
        assertEq(half1, address(0));
    }

    /// @notice The store runs SHAKE only on the helper whose code the verifier binds.
    function test_theStoreRefusesAnotherHelper() public {
        vm.expectRevert(BadHelper.selector);
        vm.deployCode("PqKeyStore.sol:PqKeyStore", abi.encode(address(verifier)));
    }

    function firstExpandable() internal view returns (uint256 i) {
        while (!keys[i].expandable) i++;
    }
}
