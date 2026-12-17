// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

/// The gas of each operation a STARK verifier repeats, measured over many repetitions with `gasleft`:
/// a Merkle node by SHA-256 (the EVM's precompile) and by keccak-256, a multiplication in BabyBear's
/// degree-4 extension, and a permutation with Poseidon2's operation count over BabyBear at width 16.
/// The Poseidon2 stand-in uses arbitrary constants: it measures gas, and is not a hash.
/// `forge test -vv` prints each as `gas_per_<operation>`.
contract Parts {
    event log_named_uint(string key, uint256 val);

    uint256 internal constant P = 2013265921; // BabyBear: 2^31 - 2^27 + 1
    uint256 internal constant W = 11; // the extension's non-residue: x^4 = 11
    uint256 internal constant N = 2000;

    function test_sha256_node() public {
        bytes32 node = bytes32(uint256(1));
        bytes32 sibling = bytes32(uint256(2));
        uint256 start = gasleft();
        for (uint256 i = 0; i < N; i++) {
            node = sha256(abi.encodePacked(node, sibling));
        }
        emit log_named_uint("gas_per_sha256_node", (start - gasleft()) / N);
        require(node != bytes32(0), "kept");
    }

    function test_keccak_node() public {
        bytes32 node = bytes32(uint256(1));
        bytes32 sibling = bytes32(uint256(2));
        uint256 start = gasleft();
        for (uint256 i = 0; i < N; i++) {
            node = keccak256(abi.encodePacked(node, sibling));
        }
        emit log_named_uint("gas_per_keccak_node", (start - gasleft()) / N);
        require(node != bytes32(0), "kept");
    }

    function ext4Mul(uint256[4] memory a, uint256[4] memory b) internal pure returns (uint256[4] memory c) {
        unchecked {
            c[0] = addmod(
                mulmod(a[0], b[0], P),
                mulmod(W, addmod(addmod(mulmod(a[1], b[3], P), mulmod(a[2], b[2], P), P), mulmod(a[3], b[1], P), P), P),
                P
            );
            c[1] = addmod(
                addmod(mulmod(a[0], b[1], P), mulmod(a[1], b[0], P), P),
                mulmod(W, addmod(mulmod(a[2], b[3], P), mulmod(a[3], b[2], P), P), P),
                P
            );
            c[2] = addmod(
                addmod(addmod(mulmod(a[0], b[2], P), mulmod(a[1], b[1], P), P), mulmod(a[2], b[0], P), P),
                mulmod(W, mulmod(a[3], b[3], P), P),
                P
            );
            c[3] = addmod(
                addmod(addmod(mulmod(a[0], b[3], P), mulmod(a[1], b[2], P), P), mulmod(a[2], b[1], P), P),
                mulmod(a[3], b[0], P),
                P
            );
        }
    }

    function test_babybear_ext4_mul() public {
        uint256[4] memory a = [uint256(3), 5, 7, 11];
        uint256[4] memory b = [uint256(13), 17, 19, 23];
        uint256 start = gasleft();
        for (uint256 i = 0; i < N; i++) {
            a = ext4Mul(a, b);
        }
        emit log_named_uint("gas_per_babybear_ext4_mul", (start - gasleft()) / N);
        require(a[0] < P, "kept");
    }

    /// x^7, Poseidon2's S-box over BabyBear.
    function sbox(uint256 x) internal pure returns (uint256) {
        uint256 x2 = mulmod(x, x, P);
        uint256 x3 = mulmod(x2, x, P);
        return mulmod(mulmod(x3, x3, P), x, P);
    }

    function test_poseidon2_babybear_width16() public {
        uint256[16] memory s;
        for (uint256 i = 0; i < 16; i++) {
            s[i] = i + 1;
        }
        uint256 reps = 50;
        uint256 start = gasleft();
        for (uint256 r = 0; r < reps; r++) {
            // 8 full rounds: a constant and the S-box on every element, then the external layer.
            for (uint256 round = 0; round < 8; round++) {
                uint256 sum = 0;
                for (uint256 i = 0; i < 16; i++) {
                    s[i] = sbox(addmod(s[i], round + i, P));
                    sum = addmod(sum, s[i], P);
                }
                for (uint256 i = 0; i < 16; i++) {
                    s[i] = addmod(addmod(s[i], s[i], P), sum, P);
                }
            }
            // 13 partial rounds: a constant and the S-box on the first element, then the internal layer.
            for (uint256 round = 0; round < 13; round++) {
                s[0] = sbox(addmod(s[0], round, P));
                uint256 sum = 0;
                for (uint256 i = 0; i < 16; i++) {
                    sum = addmod(sum, s[i], P);
                }
                for (uint256 i = 0; i < 16; i++) {
                    s[i] = addmod(mulmod(s[i], i + 2, P), sum, P);
                }
            }
        }
        emit log_named_uint("gas_per_poseidon2_babybear_width16", (start - gasleft()) / reps);
        require(s[0] < P, "kept");
    }

    /// The same permutation's operations in assembly, as a verifier tuned for gas would run them: the state
    /// in scratch memory, no bounds checks. `degree` is the S-box's (7 over BabyBear, 3 over KoalaBear) and
    /// `partialRounds` the number of partial rounds (13 and 20), at width 16 with 8 full rounds.
    function poseidon2Assembly(uint256 p, uint256 degree, uint256 partialRounds) internal pure returns (uint256 out) {
        assembly {
            let s := mload(0x40)
            for { let i := 0 } lt(i, 16) { i := add(i, 1) } { mstore(add(s, mul(i, 32)), add(i, 1)) }
            function sbox(x, q, d) -> y {
                let x2 := mulmod(x, x, q)
                y := mulmod(x2, x, q)
                if eq(d, 7) {
                    y := mulmod(mulmod(y, y, q), x, q)
                }
            }
            for { let round := 0 } lt(round, 8) { round := add(round, 1) } {
                let sum := 0
                for { let i := 0 } lt(i, 16) { i := add(i, 1) } {
                    let at := add(s, mul(i, 32))
                    let x := sbox(addmod(mload(at), add(round, i), p), p, degree)
                    mstore(at, x)
                    sum := addmod(sum, x, p)
                }
                for { let i := 0 } lt(i, 16) { i := add(i, 1) } {
                    let at := add(s, mul(i, 32))
                    let x := mload(at)
                    mstore(at, addmod(addmod(x, x, p), sum, p))
                }
            }
            for { let round := 0 } lt(round, partialRounds) { round := add(round, 1) } {
                mstore(s, sbox(addmod(mload(s), round, p), p, degree))
                let sum := 0
                for { let i := 0 } lt(i, 16) { i := add(i, 1) } { sum := addmod(sum, mload(add(s, mul(i, 32))), p) }
                for { let i := 0 } lt(i, 16) { i := add(i, 1) } {
                    let at := add(s, mul(i, 32))
                    mstore(at, addmod(mulmod(mload(at), add(i, 2), p), sum, p))
                }
            }
            out := mload(s)
        }
    }

    function test_poseidon2_babybear_width16_assembly() public {
        uint256 reps = 50;
        uint256 out;
        uint256 start = gasleft();
        for (uint256 r = 0; r < reps; r++) {
            out ^= poseidon2Assembly(P, 7, 13);
        }
        emit log_named_uint("gas_per_poseidon2_babybear_width16_assembly", (start - gasleft()) / reps);
        require(out < P, "kept");
    }

    function test_poseidon2_koalabear_width16_assembly() public {
        uint256 koalaBear = 2130706433; // 2^31 - 2^24 + 1
        uint256 reps = 50;
        uint256 out;
        uint256 start = gasleft();
        for (uint256 r = 0; r < reps; r++) {
            out ^= poseidon2Assembly(koalaBear, 3, 20);
        }
        emit log_named_uint("gas_per_poseidon2_koalabear_width16_assembly", (start - gasleft()) / reps);
        require(out < koalaBear, "kept");
    }
}
