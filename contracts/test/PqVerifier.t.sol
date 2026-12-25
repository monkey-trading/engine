// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {console} from "forge-std/Test.sol";

import {IPqKeyStore, PqVerifier} from "../src/PqVerifier.sol";
import {MlDsa65Harness} from "./helpers/MlDsa65Harness.sol";

/// @notice An inner verifier that answers every query with one fixed reply, or reverts, or burns its gas.
contract InnerStandIn {
    uint256 internal immutable mode;

    constructor(uint256 mode_) {
        mode = mode_;
    }

    fallback() external {
        uint256 m = mode;
        assembly {
            switch m
            case 0 {
                // false
                mstore(0, 0)
                return(0, 32)
            }
            case 1 { revert(0, 0) }
            case 2 { return(0, 0) }
            case 3 {
                // a word that is neither false nor true
                mstore(0, 2)
                return(0, 32)
            }
            case 4 {
                // true, followed by a second word
                mstore(0, 1)
                mstore(32, 1)
                return(0, 64)
            }
            default {
                for {} 1 {} {}
            }
        }
    }
}

/// @notice An inner verifier that accepts only when its call arrived with at least `VERIFY_GAS` less a margin
///         for decoding: whether `PqVerifier` forwarded its whole cap.
contract GasProbeInner {
    function verify(bytes calldata, bytes calldata, bytes calldata, bytes calldata) external view returns (bool) {
        return gasleft() >= 2_000_000 - 2_000;
    }
}

/// @notice `PqVerifier` over the pinned verifier and the key store: the engine's message, the key the store
///         names, every reply but `true` refused, and the gas it takes and is given.
contract PqVerifierTest is MlDsa65Harness {
    PqVerifier internal pq;

    function setUp() public override {
        super.setUp();
        pq = new PqVerifier(address(verifier), IPqKeyStore(address(keyStore)));
    }

    /// @notice Every valid signature in the fixtures over `engine.hybrid.v1 ‖ digest`, the message
    ///         `engine_wire::pq_message` builds, verifies for its digest under its key's id, and under no other
    ///         digest or key.
    function test_aSignatureOverTheEnginesMessageVerifiesForItsDigestAndKeyAlone() public {
        MlDsaCase[] memory all = cases("cases-random.json");
        MlDsaCase[] memory engine = new MlDsaCase[](all.length);
        uint256 count;
        for (uint256 i = 0; i < all.length; i++) {
            if (isEngineMessage(all[i]) && all[i].expected) engine[count++] = all[i];
        }
        assertEq(count, 32, "each random key's engine-message signature");
        for (uint256 i = 0; i < count; i++) {
            MlDsaCase memory c = engine[i];
            uint256 other = engine[(i + 1) % count].key;
            handle(c.key);
            handle(other);
            bytes32 digest = digestOf(c.msg);
            bytes32 id = keccak256(keys[c.key].pk);
            assertEq(pq.verify(id, digest, c.sig), pq.MAGIC(), c.name);
            assertEq(pq.verify(id, digest ^ bytes32(uint256(1)), c.sig), pq.REFUSED(), "another digest");
            assertEq(pq.verify(keccak256(keys[other].pk), digest, c.sig), pq.REFUSED(), "another stored key");
        }
    }

    /// @notice A key the store does not hold, a malformed signature on which the verifier reverts, and an
    ///         empty one are refusals, not reverts.
    function test_anUnknownKeyAndAMalformedSignatureAreRefused() public {
        MlDsaCase memory c = engineCase();
        handle(c.key);
        bytes32 id = keccak256(keys[c.key].pk);
        bytes32 digest = digestOf(c.msg);
        assertEq(pq.verify(keccak256("no such key"), digest, c.sig), pq.REFUSED());
        assertEq(pq.verify(bytes32(0), digest, c.sig), pq.REFUSED());
        bytes memory short = new bytes(3308);
        for (uint256 i = 0; i < short.length; i++) {
            short[i] = c.sig[i];
        }
        assertEq(pq.verify(id, digest, short), pq.REFUSED());
        assertEq(pq.verify(id, digest, ""), pq.REFUSED());
        bytes memory flipped = bytes.concat(c.sig);
        flipped[100] ^= 0x01;
        assertEq(pq.verify(id, digest, flipped), pq.REFUSED());
    }

    /// @notice Only a call that returns one word holding `true` is an acceptance: false, a revert, no data,
    ///         another word, a longer reply and a call that runs out of gas are each refused.
    function test_eachReplyButTrueIsARefusal() public {
        MlDsaCase memory c = engineCase();
        handle(c.key);
        bytes32 id = keccak256(keys[c.key].pk);
        for (uint256 mode = 0; mode < 6; mode++) {
            PqVerifier standIn = new PqVerifier(address(new InnerStandIn(mode)), IPqKeyStore(address(keyStore)));
            assertEq(standIn.verify(id, digestOf(c.msg), c.sig), pq.REFUSED());
        }
    }

    function test_theWrapperRefusesAVerifierWithoutCode() public {
        address nobody = makeAddr("nobody");
        vm.expectRevert(abi.encodeWithSelector(PqVerifier.NoCode.selector, nobody));
        new PqVerifier(nobody, IPqKeyStore(address(keyStore)));
    }

    function test_theWrapperRefusesAStoreWithoutCode() public {
        address nobody = makeAddr("nobody");
        vm.expectRevert(abi.encodeWithSelector(PqVerifier.NoCode.selector, nobody));
        new PqVerifier(address(verifier), IPqKeyStore(nobody));
    }

    /// @notice From a cold start, `PqVerifier` forwards its whole cap to the verifier once the call covers the cap
    ///         by 64/63 and the wrapper's own cost, and a call given less starves the verifier and is refused.
    function test_aStarvedVerifierIsRefused() public {
        MlDsaCase memory c = engineCase();
        handle(c.key);
        bytes32 id = keccak256(keys[c.key].pk);
        PqVerifier probed = new PqVerifier(address(new GasProbeInner()), IPqKeyStore(address(keyStore)));
        assertEq(probed.VERIFY_GAS(), 2_000_000, "the probe holds the inner cap");
        coolAll(probed, c.key);
        assertEq(
            probed.verify{gas: 2_100_000}(id, digestOf(c.msg), c.sig), probed.MAGIC(), "the whole cap is forwarded"
        );
        coolAll(probed, c.key);
        assertEq(probed.verify{gas: 2_000_000}(id, digestOf(c.msg), c.sig), probed.REFUSED(), "a starved call refuses");
    }

    /// @notice From a cold start, the gas a call to `PqVerifier` uses on each costliest input, and the least it
    ///         needs on the valid ones, against the verifier's cap; recorded in `snapshots/PqVerifier.json`. The
    ///         crafted input is invalid and refused at any gas, so only its gas used is measured.
    function test_gasThroughTheWrapperIsWithinTheVerifiersCap() public {
        MlDsaCase[] memory costly = cases("cases-adversarial.json");
        uint256 mostUsed;
        uint256 mostNeeded;
        for (uint256 i = 0; i < costly.length; i++) {
            MlDsaCase memory c = costly[i];
            handle(c.key);
            bytes memory data = abi.encodeCall(PqVerifier.verify, (keccak256(keys[c.key].pk), digestOf(c.msg), c.sig));
            coolAll(pq, c.key);
            uint256 before = gasleft();
            (bool ok, bytes memory ret) = address(pq).staticcall{gas: 10_000_000}(data);
            uint256 used = before - gasleft();
            assertTrue(ok);
            assertEq(bytes4(ret), c.expected ? pq.MAGIC() : pq.REFUSED(), c.name);
            console.log(c.name);
            console.log("  gas used:", used);
            mostUsed = used > mostUsed ? used : mostUsed;
            if (c.expected) {
                uint256 least = leastGas(data, c.key);
                console.log("  least gas:", least);
                mostNeeded = least > mostNeeded ? least : mostNeeded;
            }
        }
        vm.snapshotValue("PqVerifier", "verifyGasUsedCostliestInput", mostUsed);
        vm.snapshotValue("PqVerifier", "verifyLeastGasCostliestValidInput", mostNeeded);
        assertLt(mostNeeded, pq.VERIFY_GAS(), "the verifier's cap covers the costliest valid input and the wrapper");
        assertLt(mostUsed, pq.VERIFY_GAS(), "and the crafted one");
    }

    // ── Helpers ──

    /// @notice The least gas `data`, a valid signature's query, needs through `pq` to be accepted, found by
    ///         halving with every account cold.
    function leastGas(bytes memory data, uint256 key) internal returns (uint256) {
        uint256 lo = 100_000;
        uint256 hi = 10_000_000;
        while (hi - lo > 1) {
            uint256 mid = (lo + hi) / 2;
            if (verdictWith(data, mid, key) == pq.MAGIC()) hi = mid;
            else lo = mid;
        }
        return hi;
    }

    /// @notice `pq`'s reply to `data` under `gas`, every account cold; an out-of-gas call reads as no reply.
    function verdictWith(bytes memory data, uint256 gas, uint256 key) internal returns (bytes4) {
        coolAll(pq, key);
        (bool ok, bytes memory ret) = address(pq).staticcall{gas: gas}(data);
        return ok && ret.length == 32 ? bytes4(ret) : bytes4(0);
    }

    /// @notice Cools every account a query reads, after the getters that read them have run.
    function coolAll(PqVerifier target, uint256 key) internal {
        (address p0, address p1) = keyStore.halves(keccak256(keys[key].pk));
        address inner = target.verifier();
        vm.cool(address(target));
        vm.cool(address(keyStore));
        vm.cool(address(verifier));
        vm.cool(inner);
        vm.cool(helper);
        vm.cool(p0);
        vm.cool(p1);
    }

    /// @notice Whether `c` signs `engine.hybrid.v1 ‖ digest` with an empty context, as the enclave does.
    function isEngineMessage(MlDsaCase memory c) internal pure returns (bool) {
        return c.msg.length == 48 && c.ctx.length == 0 && bytes16(c.msg) == "engine.hybrid.v1";
    }

    function engineCase() internal view returns (MlDsaCase memory c) {
        c = cases("cases-random.json")[0];
        require(isEngineMessage(c) && c.expected, "the first random case signs the engine's message");
    }

    function digestOf(bytes memory m) internal pure returns (bytes32 digest) {
        assembly {
            digest := mload(add(m, 48))
        }
    }
}
