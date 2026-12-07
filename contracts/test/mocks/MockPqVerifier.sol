// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Vm} from "forge-std/Vm.sol";

import {PqVerifier} from "../../src/PqVerifier.sol";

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
