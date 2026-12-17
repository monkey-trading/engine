// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {IPqKeyStore, PqVerifier} from "../src/PqVerifier.sol";
import {StandbyVouch, standbyVouchDigest} from "../src/StandbyCheck.sol";
import {MlDsa65Harness} from "./helpers/MlDsa65Harness.sol";

/// `test/fixtures/standby-vouch-hybrid.json` is the vector the node's hybrid vouch and these contracts share: a vouch
/// for a fresh standby key pair, signed with both halves by the node's hybrid signer under the test key 0x1234 with the
/// published development ML-DSA seed, over the `engine.standby-vouch.v2` digest naming the standby key's PQ key id and
/// the code hashes the node computes for its blob (`crates/node/src/standby_key/tests/vector.rs` writes and checks it).
/// This holds the schedule's digest, the key store's on-chain expansion of the standby key and the pinned ML-DSA-65
/// verifier to it: the digest is the node's, the store records the code hashes the node rebuilt, and both halves verify
/// under the voucher's pair and no other.
contract StandbyVouchHybridVectorTest is MlDsa65Harness {
    string internal vector;
    PqVerifier internal pq;

    function setUp() public override {
        super.setUp();
        pq = new PqVerifier(address(verifier), IPqKeyStore(address(keyStore)));
        vector = vm.readFile(string.concat(vm.projectRoot(), "/test/fixtures/standby-vouch-hybrid.json"));
    }

    function test_theDigestAndTheBlobsCodeHashesAreTheNodes() public {
        StandbyVouch memory vouched = _vouched();
        assertEq(_digest(vouched), vm.parseJsonBytes32(vector, ".digest"), "the schedule's digest is the node's");
        bytes32 keyId = keyStore.deploy(vm.parseJsonBytes(vector, ".pqPublicKey"));
        assertEq(keyId, vouched.pqKeyId, "the key id is keccak256 of the key");
        (,, bytes32 codeHash0, bytes32 codeHash1) = keyStore.blobs(keyId);
        assertEq(codeHash0, vouched.codeHash0, "the store records the code hash of half 0 the node rebuilt");
        assertEq(codeHash1, vouched.codeHash1, "the store records the code hash of half 1 the node rebuilt");
    }

    function test_bothHalvesVerifyUnderTheVouchersPairAndNoOther() public {
        bytes32 digest = vm.parseJsonBytes32(vector, ".digest");
        bytes memory signature = vm.parseJsonBytes(vector, ".signature");
        assertEq(
            ECDSA.recover(digest, signature), vm.parseJsonAddress(vector, ".voucher"), "ECDSA recovers the voucher"
        );
        bytes32 voucherKey = keyStore.deploy(vm.parseJsonBytes(vector, ".voucherPqPublicKey"));
        assertEq(voucherKey, vm.parseJsonBytes32(vector, ".voucherPqKeyId"), "the voucher's key id");
        bytes memory half = vm.parseJsonBytes(vector, ".pqSignature");
        assertEq(pq.verify(voucherKey, digest, half), pq.MAGIC(), "the ML-DSA-65 half verifies under the voucher's key");

        bytes memory altered = bytes.concat(half);
        altered[100] ^= 0x01;
        assertEq(pq.verify(voucherKey, digest, altered), pq.REFUSED(), "an altered half");
        // The half pairs the key with its own ML-DSA-65 key and blob alone: over a digest naming another, it fails.
        StandbyVouch memory other = _vouched();
        other.pqKeyId = keccak256("another ML-DSA-65 key");
        assertEq(pq.verify(voucherKey, _digest(other), half), pq.REFUSED(), "another key's pairing");
        other = _vouched();
        other.codeHash1 = keccak256("another blob half");
        assertEq(pq.verify(voucherKey, _digest(other), half), pq.REFUSED(), "another blob's pairing");
        bytes32 standbyKey = keyStore.deploy(vm.parseJsonBytes(vector, ".pqPublicKey"));
        assertEq(pq.verify(standbyKey, digest, half), pq.REFUSED(), "under the standby key, not the voucher's");
    }

    // ── Helpers ──

    /// @dev What the vector's vouch binds.
    function _vouched() internal view returns (StandbyVouch memory) {
        return StandbyVouch(
            vm.parseJsonAddress(vector, ".candidate"),
            vm.parseJsonAddress(vector, ".key"),
            vm.parseJsonBytes32(vector, ".pqKeyId"),
            vm.parseJsonBytes32(vector, ".codeHash0"),
            vm.parseJsonBytes32(vector, ".codeHash1"),
            vm.parseJsonBytes32(vector, ".release"),
            uint64(vm.parseJsonUint(vector, ".nonce")),
            uint64(vm.parseJsonUint(vector, ".expiry"))
        );
    }

    /// @dev The schedule's digest for `vouched` under the vector's chain, vault, registry and schedule.
    function _digest(StandbyVouch memory vouched) internal view returns (bytes32) {
        return standbyVouchDigest(
            vm.parseJsonUint(vector, ".chainId"),
            vm.parseJsonAddress(vector, ".vault"),
            vm.parseJsonAddress(vector, ".registry"),
            vm.parseJsonAddress(vector, ".schedule"),
            vouched
        );
    }
}
