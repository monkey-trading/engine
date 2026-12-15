// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {SSTORE2} from "sstore2/SSTORE2.sol";
import {nttFw} from "./zknox/ZKNOX_NTT_dilithium.sol";
import {f1600Fast170, shake256Any} from "./zknox/ZKNOX_shake_fast.sol";

/// @title PqKeyStore
/// @notice Binds each ML-DSA-65 public key to the expanded key blob the pinned verifier reads, by expanding
///         the key on chain: a blob exists here only as the canonical expansion of the key whose id names it,
///         since a blob that is not could define another verification relation. `PqVerifier` reads a key's
///         blob from here by its PQ key id, keccak256 of the 1,952-byte FIPS 204 public key.
/// @notice A blob is two halves, each deployed as contract code (SSTORE2): abi.encode(abi.encode(uint256[][][]
///         A rows), bytes tr, abi.encode(uint256[][] t1)), A_hat = ExpandA(rho) and t1_hat = NTT(t1 * 2^13) in
///         FIPS 204's NTT order, eight 32-bit coefficients a word (coefficient 8m + f in bits 32f of word m),
///         tr = SHAKE256(pk, 64); half 0 holds rows 0..2 and t1[0..2], half 1 rows 3..5 and t1[3..5].
/// @dev Anyone may deploy a key, so a key can be stored ahead of the timelock batch that installs it. SHAKE128
///      and SHAKE256 run on the Keccak-f[1600] helper the verifier binds by code hash.
contract PqKeyStore {
    uint256 internal constant Q = 8380417;
    uint256 internal constant PK_BYTES = 1952;
    /// @dev keccak256 of the helper's runtime, as `ZKNOX_dilithium65` binds it.
    bytes32 internal constant F1600_CODEHASH = 0x4afb4435879cdf8e50474c7aab2bc3a679caed432550ad6dba64f509309a817b;

    /// @notice A key's blob: the two halves' addresses and their code hashes, which a reviewer holds to the
    ///         expansion it rebuilds from the attested key.
    struct Blob {
        address half0;
        address half1;
        bytes32 codeHash0;
        bytes32 codeHash1;
    }

    address public immutable f1600Helper;

    /// @notice Each stored key's blob, by PQ key id; zero for a key never deployed.
    mapping(bytes32 keyId => Blob blob) public blobs;

    error BadHelper();
    error BadPublicKeyLength();

    /// @notice Key `keyId`'s blob was expanded and stored.
    event KeyDeployed(bytes32 indexed keyId, address half0, address half1, bytes32 codeHash0, bytes32 codeHash1);

    constructor(address helper) {
        if (helper.codehash != F1600_CODEHASH) revert BadHelper();
        f1600Helper = helper;
    }

    /// @notice Expands `pk` and stores its blob under its PQ key id. A key already stored keeps its blob, and
    ///         the call returns its id and writes nothing.
    /// @return keyId keccak256 of `pk`
    function deploy(bytes calldata pk) external returns (bytes32 keyId) {
        if (pk.length != PK_BYTES) revert BadPublicKeyLength();
        keyId = keccak256(pk);
        if (blobs[keyId].half0 != address(0)) return keyId;
        (bytes memory h0, bytes memory h1) = expand(pk);
        address half0 = SSTORE2.write(h0);
        address half1 = SSTORE2.write(h1);
        blobs[keyId] = Blob(half0, half1, half0.codehash, half1.codehash);
        emit KeyDeployed(keyId, half0, half1, half0.codehash, half1.codehash);
    }

    /// @notice The two halves of key `keyId`'s blob, both zero for a key never deployed.
    function halves(bytes32 keyId) external view returns (address half0, address half1) {
        Blob storage blob = blobs[keyId];
        return (blob.half0, blob.half1);
    }

    /// @notice The two halves of `pk`'s expanded key, without deploying them.
    function expand(bytes calldata pk) public view returns (bytes memory half0, bytes memory half1) {
        if (pk.length != PK_BYTES) revert BadPublicKeyLength();
        bytes memory key = pk;
        bytes memory tr = shake256Any(key, 64, f1600Helper);
        uint256[][][] memory low = new uint256[][][](3);
        uint256[][][] memory high = new uint256[][][](3);
        uint256[][] memory t1Low = new uint256[][](3);
        uint256[][] memory t1High = new uint256[][](3);
        for (uint256 r = 0; r < 6; r++) {
            uint256[][] memory row = new uint256[][](5);
            for (uint256 s = 0; s < 5; s++) {
                row[s] = _rejNttPoly(pk[0:32], s, r);
            }
            uint256[] memory t1 = _packPoly(nttFw(_t1Shifted(pk, r)));
            if (r < 3) {
                low[r] = row;
                t1Low[r] = t1;
            } else {
                high[r - 3] = row;
                t1High[r - 3] = t1;
            }
        }
        half0 = abi.encode(abi.encode(low), tr, abi.encode(t1Low));
        half1 = abi.encode(abi.encode(high), tr, abi.encode(t1High));
    }

    /// @dev RejNTTPoly(rho || s || r) (FIPS 204 Alg. 30 and 32) on SHAKE128, packed eight coefficients a word.
    function _rejNttPoly(bytes calldata rho, uint256 s, uint256 r) internal view returns (uint256[] memory poly) {
        uint256[25] memory st;
        assembly ("memory-safe") {
            function le64(w) -> v {
                // the 8 bytes at the top of w, read little-endian
                v := shr(192, w)
                v := or(shr(8, and(v, 0xff00ff00ff00ff00)), shl(8, and(v, 0x00ff00ff00ff00ff)))
                v := or(shr(16, and(v, 0xffff0000ffff0000)), shl(16, and(v, 0x0000ffff0000ffff)))
                v := or(shr(32, v), and(shl(32, v), 0xffffffff00000000))
            }
            for { let l := 0 } lt(l, 4) { l := add(l, 1) } {
                mstore(add(st, shl(5, l)), le64(calldataload(add(rho.offset, shl(3, l)))))
            }
            // rho is 32 bytes: s, r, then the SHAKE domain bits 0x1F; the rate's last byte takes 0x80
            mstore(add(st, 128), or(or(s, shl(8, r)), shl(16, 0x1f)))
            mstore(add(st, 640), shl(56, 0x80))
        }
        poly = new uint256[](32);
        // one 168-byte squeeze block as bytes, with room for the last lane's 32-byte store
        bytes memory buf = new bytes(200);
        uint256 count;
        while (count < 256) {
            f1600Fast170(st, f1600Helper);
            assembly ("memory-safe") {
                let out := add(buf, 32)
                for { let l := 0 } lt(l, 21) { l := add(l, 1) } {
                    let v := mload(add(st, shl(5, l)))
                    v := or(shr(8, and(v, 0xff00ff00ff00ff00)), shl(8, and(v, 0x00ff00ff00ff00ff)))
                    v := or(shr(16, and(v, 0xffff0000ffff0000)), shl(16, and(v, 0x0000ffff0000ffff)))
                    v := or(shr(32, v), and(shl(32, v), 0xffffffff00000000))
                    mstore(add(out, shl(3, l)), shl(192, v))
                }
                let words := add(poly, 32)
                for { let p := 0 } and(lt(p, 168), lt(count, 256)) { p := add(p, 3) } {
                    let x := shr(232, mload(add(out, p)))
                    let z := or(or(shr(16, x), and(x, 0xff00)), shl(16, and(x, 0x7f)))
                    if lt(z, Q) {
                        let w := add(words, shl(5, shr(3, count)))
                        mstore(w, or(mload(w), shl(shl(5, and(count, 7)), z)))
                        count := add(count, 1)
                    }
                }
            }
        }
    }

    /// @dev t1[r] * 2^13 (FIPS 204 Alg. 23's 10-bit coefficients; 1023 * 2^13 = q - 1, so no reduction).
    function _t1Shifted(bytes calldata pk, uint256 r) internal pure returns (uint256[] memory t) {
        t = new uint256[](256);
        assembly ("memory-safe") {
            let src := add(pk.offset, add(32, mul(r, 320)))
            let dst := add(t, 32)
            for { let g := 0 } lt(g, 64) { g := add(g, 1) } {
                // five bytes, four 10-bit coefficients, little-endian
                let x := shr(216, calldataload(add(src, mul(g, 5))))
                let b0 := shr(32, x)
                let b1 := and(shr(24, x), 0xff)
                let b2 := and(shr(16, x), 0xff)
                let b3 := and(shr(8, x), 0xff)
                let b4 := and(x, 0xff)
                let o := add(dst, shl(7, g))
                mstore(o, shl(13, or(b0, shl(8, and(b1, 3)))))
                mstore(add(o, 32), shl(13, or(shr(2, b1), shl(6, and(b2, 15)))))
                mstore(add(o, 64), shl(13, or(shr(4, b2), shl(4, and(b3, 63)))))
                mstore(add(o, 96), shl(13, or(shr(6, b3), shl(2, b4))))
            }
        }
    }

    /// @dev 256 coefficients below 2^32 as 32 words of eight.
    function _packPoly(uint256[] memory a) internal pure returns (uint256[] memory packed) {
        packed = new uint256[](32);
        assembly ("memory-safe") {
            let src := add(a, 32)
            let dst := add(packed, 32)
            for { let m := 0 } lt(m, 32) { m := add(m, 1) } {
                let w := 0
                for { let f := 0 } lt(f, 8) { f := add(f, 1) } {
                    w := or(w, shl(shl(5, f), mload(add(src, shl(5, add(shl(3, m), f))))))
                }
                mstore(add(dst, shl(5, m)), w)
            }
        }
    }
}
