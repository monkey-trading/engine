// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {console} from "forge-std/Test.sol";
import {IZknoxMlDsa65, MlDsa65Harness} from "./helpers/MlDsa65Harness.sol";

/// @notice The pinned ML-DSA-65 verifier against the three Rust implementations' verdicts, its rules on
///         their own, what a non-canonical key blob lets through, and its gas.
contract MlDsa65VerifierTest is MlDsa65Harness {
    uint256 internal constant Q = 8380417;

    function test_acvpVectorsEndAsTheRustImplementationsAgree() public {
        assertEq(check("cases-acvp.json"), 15);
    }

    function test_wycheproofVectorsEndAsTheRustImplementationsAgree() public {
        assertEq(check("cases-wycheproof.json"), 210);
    }

    function test_randomKeySignaturesEndAsTheRustImplementationsAgree() public {
        assertEq(check("cases-random.json"), 96);
    }

    function test_malformedSignaturesEndAsTheRustImplementationsAgree() public {
        assertEq(check("cases-malformed.json"), 29);
    }

    function test_costliestInputsEndAsTheRustImplementationsAgree() public {
        assertEq(check("cases-adversarial.json"), 4);
    }

    /// @notice Under a blob whose A and t1 are zero, each case's c̃ passes the final hash, so only the rule
    ///         under test refuses it.
    function test_eachEncodingAndNormRuleHoldsOnItsOwn() public {
        string memory json = fixture("isolated.json");
        bytes memory tr = vm.parseJsonBytes(json, ".tr");
        bytes memory m = vm.parseJsonBytes(json, ".msg");
        bytes memory pk = store(degenerateHalf(tr), degenerateHalf(tr));
        IsolatedCase[] memory isolated = abi.decode(
            vm.parseJsonTypeArray(json, ".cases", "IsolatedCase(string name,bytes sig,bool expected)"), (IsolatedCase[])
        );
        uint256 wrong;
        for (uint256 i = 0; i < isolated.length; i++) {
            (bool valid, bool reverted) = verdict(pk, m, isolated[i].sig, "");
            console.log(valid ? "accepts" : (reverted ? "reverts" : "refuses"), isolated[i].name);
            if (valid != isolated[i].expected) {
                console.log("  FIPS 204 says", isolated[i].expected ? "valid" : "invalid");
                wrong++;
            }
        }
        assertEq(isolated.length, 14);
        assertEq(wrong, 0, "every rule holds");
    }

    struct IsolatedCase {
        string name;
        bytes sig;
        bool expected;
    }

    /// @notice A signature by another key over μ bound to the victim's tr verifies under the other key's A
    ///         and t1 carrying the victim's tr, which every Rust implementation refuses under both keys. A
    ///         blob is safe to bind to a key only as that key's canonical expansion.
    function test_aBlobThatIsNotItsKeysExpansionAcceptsWhatNoKeyDoes() public {
        string memory json = fixture("foreign-blob.json");
        uint256 victim = vm.parseJsonUint(json, ".victim");
        uint256 attacker = vm.parseJsonUint(json, ".attacker");
        bytes memory tr = vm.parseJsonBytes(json, ".tr");
        bytes memory m = vm.parseJsonBytes(json, ".msg");
        bytes memory sig = vm.parseJsonBytes(json, ".sig");
        for (uint256 i = 0; i < 2; i++) {
            string memory under = i == 0 ? ".underVictim" : ".underAttacker";
            assertEq(vm.parseJsonUint(json, string.concat(under, ".rustCrypto")), 0);
            assertEq(vm.parseJsonUint(json, string.concat(under, ".awsLc")), 0);
            assertEq(vm.parseJsonUint(json, string.concat(under, ".libcrux")), 0);
        }
        (bytes memory h0, bytes memory h1) = keyStore.expand(keys[attacker].pk);
        writeTr(h0, tr);
        writeTr(h1, tr);
        bytes memory forged = store(h0, h1);
        (bool underForged,) = verdict(forged, m, sig, "");
        (bool underVictim,) = verdict(handle(victim), m, sig, "");
        (bool underAttacker,) = verdict(handle(attacker), m, sig, "");
        assertTrue(underForged, "the verifier accepts it under the forged blob");
        assertFalse(underVictim, "and refuses it under the victim's canonical blob");
        assertFalse(underAttacker, "and under the attacker's");
        (address p0, address p1) = pointers(forged);
        assertTrue(p0.codehash != keys[victim].codeHash0 && p1.codehash != keys[victim].codeHash1);
    }

    /// @notice Malformed expansions of one key, each with a valid signature by it: which the verifier
    ///         still accepts, refuses or reverts on, against the canonical blob's acceptance.
    function test_malformedExpansions() public {
        MlDsaCase memory c = cases("cases-random.json")[0];
        (bytes memory h0, bytes memory h1) = keyStore.expand(keys[c.key].pk);
        assertEq(readWord(h0, A00_WORD0 - 32), 32, "A[0][0] is where the layout puts it");
        assertEq(readWord(h0, T1_0_WORD0 - 32), 32, "t1[0] is where the layout puts it");
        assertEq(readWord(h0, TR_AT - 32), 64, "tr is where the layout puts it");
        string[11] memory names = [
            "canonical",
            "A[0][0][0] + q (same residue)",
            "A[0][0][0] + 1",
            "A[0][0][0] = 2^32 - 1",
            "t1[0][0] + q (same residue)",
            "tr's first byte flipped",
            "halves swapped",
            "half 1 of another key",
            "a byte appended to each half",
            "half 0 one byte short",
            "t1[1] read from t1[0]'s place"
        ];
        bool[11] memory valid;
        bool[11] memory reverted;
        for (uint256 i = 0; i < names.length; i++) {
            bytes memory pk = mutatedHandle(i, h0, h1, c);
            (valid[i], reverted[i]) = verdict(pk, c.msg, c.sig, c.ctx);
            console.log(valid[i] ? "accepts" : (reverted[i] ? "reverts" : "refuses"), names[i]);
        }
        // Observed at the pinned commit: a blob's bytes are not unique to its key, and a wrong
        // coefficient changes the relation without any check noticing.
        assertTrue(valid[0] && valid[1] && valid[4] && valid[8], "same-residue and padded blobs still accept");
        assertTrue(!valid[2] && !valid[3] && !valid[5] && !valid[6] && !valid[7] && !valid[10]);
        assertTrue(reverted[9] && !reverted[2] && !reverted[10], "only the short half reverts");
    }

    /// @notice The least gas the verifier needs, forwarded as a `staticcall`'s cap from a cold start, for
    ///         a typical signature and for each costliest input: the floor of `PqVerifier`'s cap.
    function test_leastGasAVerificationNeeds() public {
        MlDsaCase[] memory typical = cases("cases-random.json");
        MlDsaCase[] memory costly = cases("cases-adversarial.json");
        logLeast(typical[0]);
        logLeast(typical[1]);
        for (uint256 i = 0; i < costly.length; i++) {
            logLeast(costly[i]);
        }
    }

    /// @notice The gas of deploying a blob through `setKey`, and of expanding a key on chain with and
    ///         without deploying it, inside this test's transaction.
    function test_blobGas() public {
        bytes memory pk = keys[cases("cases-random.json")[0].key].pk;
        uint256 g = gasleft();
        (bytes memory h0, bytes memory h1) = keyStore.expand(pk);
        console.log("expand (no deployment):", g - gasleft());
        g = gasleft();
        store(h0, h1);
        console.log("setKey (deploy both halves):", g - gasleft());
        g = gasleft();
        keyStore.deploy(pk);
        console.log("expand and deploy:", g - gasleft());
    }

    // ── Helpers ──

    /// @notice Holds each case of `name` to the Rust implementations' verdict; returns how many it held.
    function check(string memory name) internal returns (uint256) {
        MlDsaCase[] memory all = cases(name);
        uint256 disagree;
        uint256 rustDisagree;
        uint256 least = type(uint256).max;
        uint256 most;
        for (uint256 i = 0; i < all.length; i++) {
            MlDsaCase memory c = all[i];
            bytes memory pk = handle(c.key);
            uint256 g = gasleft();
            (bool valid, bool reverted) = verdict(pk, c.msg, c.sig, c.ctx);
            g -= gasleft();
            if (valid) {
                least = g < least ? g : least;
                most = g > most ? g : most;
            }
            if (!c.agree) rustDisagree++;
            if (valid != c.expected) {
                disagree++;
                console.log("DISAGREES:", c.name, reverted ? "(reverted)" : "");
            }
        }
        console.log(name, "cases:", all.length);
        console.log("  verifier disagreements:", disagree);
        console.log("  Rust disagreements:", rustDisagree);
        if (most != 0) console.log("  gas of an accepted verification, in-test (min, max):", least, most);
        assertEq(disagree, 0, "the verifier agrees with the Rust implementations");
        assertEq(rustDisagree, 0, "the Rust implementations agree");
        return all.length;
    }

    /// @notice Logs the least gas `c` verifies within, found by halving with every account cold.
    function logLeast(MlDsaCase memory c) internal {
        bytes memory pk = handle(c.key);
        (address p0, address p1) = pointers(pk);
        bytes memory data = abi.encodeCall(IZknoxMlDsa65.verify, (pk, c.msg, c.sig, c.ctx));
        uint256 lo = 100_000;
        uint256 hi = 10_000_000;
        (bool fits, bytes memory full) = address(verifier).staticcall{gas: hi}(data);
        require(fits, "the verification fits in 10M gas");
        while (hi - lo > 1) {
            uint256 mid = (lo + hi) / 2;
            vm.cool(address(verifier));
            vm.cool(helper);
            vm.cool(p0);
            vm.cool(p1);
            (bool ok, bytes memory ret) = address(verifier).staticcall{gas: mid}(data);
            if (ok) {
                hi = mid;
                full = ret;
            } else {
                lo = mid;
            }
        }
        console.log(c.name);
        console.log("  least gas, verdict:", hi, abi.decode(full, (bool)) ? "accepts" : "refuses");
    }

    /// @notice The handle of mutation `i` of the blob `h0`, `h1` (see `test_malformedExpansions`).
    function mutatedHandle(uint256 i, bytes memory h0, bytes memory h1, MlDsaCase memory c)
        internal
        returns (bytes memory)
    {
        bytes memory a = bytes.concat(h0);
        bytes memory b = bytes.concat(h1);
        if (i == 1) setField(a, A00_WORD0, 0, getField(a, A00_WORD0, 0) + Q);
        if (i == 2) setField(a, A00_WORD0, 0, (getField(a, A00_WORD0, 0) + 1) % Q);
        if (i == 3) setField(a, A00_WORD0, 0, 0xffffffff);
        if (i == 4) setField(a, T1_0_WORD0, 0, getField(a, T1_0_WORD0, 0) + Q);
        if (i == 5) {
            a[TR_AT] = a[TR_AT] ^ bytes1(0x01);
            b[TR_AT] = b[TR_AT] ^ bytes1(0x01);
        }
        if (i == 6) {
            (address p0, address p1) = pointers(store(a, b));
            return abi.encodePacked(p1, p0);
        }
        if (i == 7) (, b) = keyStore.expand(keys[c.key + 1].pk);
        if (i == 8) {
            a = bytes.concat(a, hex"00");
            b = bytes.concat(b, hex"00");
        }
        if (i == 9) {
            assembly {
                mstore(a, sub(mload(a), 1))
            }
        }
        if (i == 10) {
            // t1's three offsets sit just before its first polynomial's length word
            uint256 offsets = T1_0_WORD0 - 32 - 96;
            uint256 first = readWord(a, offsets);
            writeWord(a, offsets + 32, first);
        }
        if (a.length == HALF_BYTES && b.length == HALF_BYTES) return store(a, b);
        return abi.encodePacked(storeRaw(a), storeRaw(b));
    }

    /// @notice Deploys `data` as SSTORE2 does, a STOP byte before it, whatever its length.
    function storeRaw(bytes memory data) internal returns (address pointer) {
        bytes memory code = bytes.concat(hex"00", data);
        bytes memory init = abi.encodePacked(hex"61", uint16(code.length), hex"8061000b5f395ff3", code);
        assembly {
            pointer := create(0, add(init, 32), mload(init))
        }
        require(pointer != address(0), "the half deploys");
    }

    /// @notice A half whose A and t1 are zero, carrying `tr`.
    function degenerateHalf(bytes memory tr) internal pure returns (bytes memory half) {
        uint256[][][] memory rows = new uint256[][][](3);
        uint256[][] memory t1 = new uint256[][](3);
        for (uint256 i = 0; i < 3; i++) {
            rows[i] = new uint256[][](5);
            for (uint256 j = 0; j < 5; j++) {
                rows[i][j] = new uint256[](32);
            }
            t1[i] = new uint256[](32);
        }
        half = abi.encode(abi.encode(rows), tr, abi.encode(t1));
        require(half.length == HALF_BYTES, "a degenerate half has the canonical shape");
    }

    /// @notice Writes `tr` over the 64 bytes a half holds it in.
    function writeTr(bytes memory half, bytes memory tr) internal pure {
        for (uint256 i = 0; i < 64; i++) {
            half[TR_AT + i] = tr[i];
        }
    }

    /// @notice The two pointers a handle names.
    function pointers(bytes memory pk) internal pure returns (address p0, address p1) {
        assembly {
            p0 := shr(96, mload(add(pk, 32)))
            p1 := shr(96, mload(add(pk, 52)))
        }
    }

    function readWord(bytes memory b, uint256 offset) internal pure returns (uint256 w) {
        assembly {
            w := mload(add(add(b, 32), offset))
        }
    }

    function writeWord(bytes memory b, uint256 offset, uint256 w) internal pure {
        assembly {
            mstore(add(add(b, 32), offset), w)
        }
    }
}
