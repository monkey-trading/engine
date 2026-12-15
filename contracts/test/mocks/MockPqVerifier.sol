// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Vm} from "forge-std/Vm.sol";

import {PqVerifier} from "../../src/PqVerifier.sol";
import {Vault} from "../../src/Vault.sol";

// The PQ key id the vault tests install: any nonzero id, since the stand-ins read no key.
bytes32 constant TEST_PQ_KEY = keccak256("test enclave ML-DSA-65 key");

Vm constant VM = Vm(address(uint160(uint256(keccak256("hevm cheat code")))));
address constant ACCEPTING_PQ_VERIFIER = address(uint160(uint256(keccak256("accepting PqVerifier"))));

/// @notice A stand-in `PqVerifier` that accepts every ML-DSA signature, for the tests that exercise the vault's
/// other rules with ECDSA signatures alone. It is put in place by a cheatcode, so a constructor argument that
/// names it does not take the call an `expectRevert` waits for.
function acceptingPqVerifier() returns (PqVerifier) {
    VM.etch(ACCEPTING_PQ_VERIFIER, type(AcceptingPqVerifier).runtimeCode);
    return PqVerifier(ACCEPTING_PQ_VERIFIER);
}

/// @notice Accepts every signature.
contract AcceptingPqVerifier {
    function verify(bytes32, bytes32, bytes calldata) external pure returns (bytes4) {
        return PqVerifier.verify.selector;
    }
}

/// @notice A stand-in `PqVerifier` that answers every query with the word it was built with.
contract MockPqVerifier {
    bytes4 public immutable answer;

    constructor(bytes4 answer_) {
        answer = answer_;
    }

    function verify(bytes32, bytes32, bytes calldata) external view returns (bytes4) {
        return answer;
    }
}

address constant ENCODING_PQ_VERIFIER = address(uint160(uint256(keccak256("encoding PqVerifier"))));

/// @notice A stand-in `PqVerifier` that takes `pqSign(keyId, digest)`, and nothing else, as key `keyId`'s ML-DSA-65
/// signature over `digest`: a test signs with that encoding and forges with anything else. Put in place by a
/// cheatcode, as `acceptingPqVerifier` is.
function encodingPqVerifier() returns (PqVerifier) {
    VM.etch(ENCODING_PQ_VERIFIER, type(EncodingPqVerifier).runtimeCode);
    return PqVerifier(ENCODING_PQ_VERIFIER);
}

/// @notice What `EncodingPqVerifier` takes as key `keyId`'s ML-DSA-65 signature over `digest`.
function pqSign(bytes32 keyId, bytes32 digest) pure returns (bytes memory) {
    return abi.encode("stand-in ML-DSA-65 signature", keyId, digest);
}

/// @notice Accepts `pqSign(keyId, digest)` alone.
contract EncodingPqVerifier {
    function verify(bytes32 keyId, bytes32 digest, bytes calldata signature) external pure returns (bytes4) {
        return
            keccak256(signature) == keccak256(pqSign(keyId, digest)) ? PqVerifier.verify.selector : bytes4(0xffffffff);
    }
}

/// @notice A `PqVerifier` stand-in that replies with something other than one word: `mode` 0 reverts, 1 returns
///         no data, 2 returns the magic value alone (four bytes), 3 returns it followed by a second word, 4
///         returns it with a low bit set, and anything else burns its gas.
contract MalformedPqVerifier {
    uint256 internal immutable mode;

    constructor(uint256 mode_) {
        mode = mode_;
    }

    fallback() external {
        uint256 m = mode;
        bytes4 magic = PqVerifier.verify.selector;
        assembly {
            mstore(0, magic)
            switch m
            case 0 { revert(0, 32) }
            case 1 { return(0, 0) }
            case 2 { return(0, 4) }
            case 3 { return(0, 64) }
            case 4 {
                mstore(0, or(magic, 1))
                return(0, 32)
            }
            default {
                for {} 1 {} {}
            }
        }
    }
}

/// @notice Writes `verifier` into the low 160 bits of `vault`'s storage slot holding `pqVerifier`, which it shares
///         with `signerSince`, as `setPqVerifier`, which refuses an address with no code, cannot.
function storePqVerifier(Vault vault, address verifier) {
    uint256 held = uint160(address(vault.pqVerifier()));
    for (uint256 i = 0; i < 64; i++) {
        uint256 word = uint256(VM.load(address(vault), bytes32(i)));
        if (uint160(word) != held) continue;
        VM.store(address(vault), bytes32(i), bytes32((word >> 160 << 160) | uint160(verifier)));
        return;
    }
    revert("no slot holds the verifier");
}
