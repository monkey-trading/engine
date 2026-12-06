// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {FaultProof} from "../src/FaultProof.sol";
import {LogHeads} from "../src/LogHeads.sol";
import {PqVerifier} from "../src/PqVerifier.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {encodingPqVerifier, MockPqVerifier, pqSign} from "./mocks/MockPqVerifier.sol";

/// `FaultProof.prove` takes both halves of both heads: ECDSA under the epoch's signer, checked first, and ML-DSA-65
/// under the epoch's PQ key, through the vault's verifier, here a stand-in that takes `pqSign`'s encoding and nothing
/// else. A pair with either head's ML-DSA half forged, missing, another head's, or under another epoch's key proves
/// nothing; a verifier that refuses everything stops proofs until the timelock repoints; an epoch a promotion began
/// proves on ECDSA alone (#1602).
contract FaultProofPqTest is LivenessTest {
    bytes internal constant FORGED = "not an ML-DSA-65 signature";

    FaultProof internal faults;

    function setUp() public {
        _deployLiveness();
        faults = new FaultProof(vault);
        _startTurn();
        _checkPq();
        _beat();
    }

    /// @dev Two heads at the next seq with different links, as a rolled-back log would have the enclave sign.
    function _conflict() internal view returns (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) {
        a = _nextHead();
        b = _nextHead();
        b.link = keccak256(abi.encode("rolled back", a.seq));
        b.signedAt = a.signedAt + 1;
    }

    function _ev(LogHeads.HeadV2 memory head, bytes memory signature, bytes memory pqSignature)
        internal
        pure
        returns (FaultProof.Evidence memory)
    {
        return FaultProof.Evidence(head, signature, pqSignature, 0);
    }

    function test_aFaultIsProvenWithBothHalvesOfBothHeads() public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        FaultProof.Evidence memory first = _ev(a, _sign(a, _signerKey()), _pqSign(a));
        FaultProof.Evidence memory second = _ev(b, _sign(b, _signerKey()), _pqSign(b));
        vm.expectEmit(address(faults));
        emit FaultProof.FaultProven(alice, turn, a.position, 1, a.seq);
        assertEq(faults.prove(1, first, second), alice);
    }

    function test_eitherHeadsBadMlDsaHalfProvesNothing() public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        (bytes memory sigA, bytes memory sigB) = (_sign(a, _signerKey()), _sign(b, _signerKey()));
        (bytes memory pqA, bytes memory pqB) = (_pqSign(a), _pqSign(b));
        // Forged, missing, the other head's, and under another epoch's key.
        bytes memory otherKey = pqSign(keccak256("another epoch's key"), _digestV2(a));
        bytes[4] memory refusedA = [FORGED, bytes(""), pqB, otherKey];
        for (uint256 i = 0; i < refusedA.length; ++i) {
            vm.expectRevert(FaultProof.InvalidPqSignature.selector);
            faults.prove(1, _ev(a, sigA, refusedA[i]), _ev(b, sigB, pqB));
            vm.expectRevert(FaultProof.InvalidPqSignature.selector);
            faults.prove(1, _ev(a, sigA, pqA), _ev(b, sigB, i == 2 ? pqA : refusedA[i]));
        }
        assertFalse(faults.proven(turn, a.position));
        assertEq(faults.prove(1, _ev(a, sigA, pqA), _ev(b, sigB, pqB)), alice);
    }

    /// The ECDSA halves are checked first: under a verifier that refuses everything, a head another key signed fails on
    /// its ECDSA half.
    function test_ecdsaIsCheckedBeforeMlDsa() public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        bytes memory sigA = _sign(a, _signerKey());
        bytes memory wrong = _sign(b, uint256(keccak256("not the enclave")));
        (bytes memory pqA, bytes memory pqB) = (_pqSign(a), _pqSign(b));
        _setPqVerifier(PqVerifier(address(new MockPqVerifier(0xffffffff))));
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faults.prove(1, _ev(a, sigA, pqA), _ev(b, wrong, pqB));
    }

    function test_aRefusingVerifierStopsProofsUntilTheTimelockRepoints() public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        FaultProof.Evidence memory first = _ev(a, _sign(a, _signerKey()), _pqSign(a));
        FaultProof.Evidence memory second = _ev(b, _sign(b, _signerKey()), _pqSign(b));
        _setPqVerifier(PqVerifier(address(new MockPqVerifier(0xffffffff))));
        vm.expectRevert(FaultProof.InvalidPqSignature.selector);
        faults.prove(1, first, second);
        _setPqVerifier(encodingPqVerifier());
        assertEq(faults.prove(1, first, second), alice);
    }

    /// An epoch a promotion began holds no PQ key: its two histories prove on their ECDSA halves alone (#1602).
    function test_aPromotedEpochProvesOnEcdsaAlone() public {
        _lapse();
        (uint64 promotedTurn, uint16 position) = schedule.promote();
        (address successor,) = schedule.revisionOf(promotedTurn, position, 0);
        assertEq(vault.signerPqAtEpoch(2), bytes32(0));
        _post(_nextHead());
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        FaultProof.Evidence memory first = _ev(a, _sign(a, _signerKey()), FORGED);
        FaultProof.Evidence memory second = _ev(b, _sign(b, _signerKey()), "");
        assertEq(faults.prove(2, first, second), successor);
    }
}
