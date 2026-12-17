// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Vm} from "forge-std/Vm.sol";

import {PqVerifier} from "../../src/PqVerifier.sol";
import {Vault} from "../../src/Vault.sol";

// The PQ key id the vault tests install: any nonzero id, since the stand-ins read no key.
bytes32 constant TEST_PQ_KEY = keccak256("test enclave ML-DSA-65 key");

Vm constant VM = Vm(address(uint160(uint256(keccak256("hevm cheat code")))));
address constant ACCEPTING_PQ_VERIFIER = address(uint160(uint256(keccak256("accepting PqVerifier"))));
address constant STAND_IN_KEY_STORE = address(uint160(uint256(keccak256("stand-in PqKeyStore"))));

/// @notice A stand-in `PqVerifier` that accepts every ML-DSA signature, for the tests that exercise the vault's
/// other rules with ECDSA signatures alone. It is put in place by a cheatcode, so a constructor argument that
/// names it does not take the call an `expectRevert` waits for.
function acceptingPqVerifier() returns (PqVerifier) {
    VM.etch(ACCEPTING_PQ_VERIFIER, type(AcceptingPqVerifier).runtimeCode);
    standInKeyStore();
    return PqVerifier(ACCEPTING_PQ_VERIFIER);
}

/// @notice The stand-in key store every stand-in verifier names (`StandInKeyStore`), put in place by a cheatcode
/// once, so the keys stored in it stay as a test moves between stand-in verifiers.
function standInKeyStore() returns (StandInKeyStore) {
    if (STAND_IN_KEY_STORE.code.length == 0) VM.etch(STAND_IN_KEY_STORE, type(StandInKeyStore).runtimeCode);
    return StandInKeyStore(STAND_IN_KEY_STORE);
}

/// @notice The code hash the stand-in key store records for half `half` of the blob of the key with PQ key id
/// `keyId`, in place of the on-chain expansion's.
function standInCodeHash(bytes32 keyId, uint256 half) pure returns (bytes32) {
    return keccak256(abi.encode("stand-in blob half", keyId, half));
}

/// @notice Stores a stand-in blob for each 1,952-byte key it is given, under the key's PQ key id, with the code hashes
/// `standInCodeHash` gives, as `PqKeyStore` stores the canonical expansion: a key of another length reverts, and a
/// key stored already keeps its blob. While `refusing`, every deployment reverts, which shows a test whether a caller
/// reached it.
contract StandInKeyStore {
    mapping(bytes32 keyId => bool stored) public stored;
    bool public refusing;

    error BadPublicKeyLength();
    error DeployRefused();

    function setRefusing(bool refusing_) external {
        refusing = refusing_;
    }

    function deploy(bytes calldata pk) external returns (bytes32 keyId) {
        if (refusing) revert DeployRefused();
        if (pk.length != 1952) revert BadPublicKeyLength();
        keyId = keccak256(pk);
        stored[keyId] = true;
    }

    function blobs(bytes32 keyId)
        external
        view
        returns (address half0, address half1, bytes32 codeHash0, bytes32 codeHash1)
    {
        if (!stored[keyId]) return (address(0), address(0), 0, 0);
        return (address(1), address(2), standInCodeHash(keyId, 0), standInCodeHash(keyId, 1));
    }
}

/// @notice Accepts every signature.
contract AcceptingPqVerifier {
    function verify(bytes32, bytes32, bytes calldata) external pure returns (bytes4) {
        return PqVerifier.verify.selector;
    }

    function keyStore() external pure returns (address) {
        return STAND_IN_KEY_STORE;
    }
}

/// @notice A stand-in `PqVerifier` that answers every query with the word it was built with, over the stand-in key
/// store.
contract MockPqVerifier {
    bytes4 public immutable answer;

    constructor(bytes4 answer_) {
        answer = answer_;
    }

    function verify(bytes32, bytes32, bytes calldata) external view returns (bytes4) {
        return answer;
    }

    function keyStore() external pure returns (address) {
        return STAND_IN_KEY_STORE;
    }
}

address constant ENCODING_PQ_VERIFIER = address(uint160(uint256(keccak256("encoding PqVerifier"))));

/// @notice A stand-in `PqVerifier` that takes `pqSign(keyId, digest)`, and nothing else, as key `keyId`'s ML-DSA-65
/// signature over `digest`: a test signs with that encoding and forges with anything else. Put in place by a
/// cheatcode, as `acceptingPqVerifier` is.
function encodingPqVerifier() returns (PqVerifier) {
    VM.etch(ENCODING_PQ_VERIFIER, type(EncodingPqVerifier).runtimeCode);
    standInKeyStore();
    return PqVerifier(ENCODING_PQ_VERIFIER);
}

/// @notice What `EncodingPqVerifier` takes as key `keyId`'s ML-DSA-65 signature over `digest`.
function pqSign(bytes32 keyId, bytes32 digest) pure returns (bytes memory) {
    return abi.encode("stand-in ML-DSA-65 signature", keyId, digest);
}

/// @notice Accepts `pqSign(keyId, digest)` alone, over the stand-in key store.
contract EncodingPqVerifier {
    function verify(bytes32 keyId, bytes32 digest, bytes calldata signature) external pure returns (bytes4) {
        return
            keccak256(signature) == keccak256(pqSign(keyId, digest)) ? PqVerifier.verify.selector : bytes4(0xffffffff);
    }

    function keyStore() external pure returns (address) {
        return STAND_IN_KEY_STORE;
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
