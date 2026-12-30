// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {FaultProof} from "../src/FaultProof.sol";
import {LogHeads} from "../src/LogHeads.sol";
import {PqVerifier} from "../src/PqVerifier.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {encodingPqVerifier, MockPqVerifier, pqSign} from "./mocks/MockPqVerifier.sol";
import {BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";

/// `FaultProof.prove` takes both halves of both heads: ECDSA under the epoch's signer over each head bound to its
/// ML-DSA half, checked first, and ML-DSA-65 under the epoch's PQ key, through the vault's verifier, here a stand-in
/// that takes `pqSign`'s encoding and nothing else. A head paired with another half than the one its ECDSA half binds
/// proves nothing; a pair with either head's ML-DSA half forged, missing, another head's, or under another epoch's
/// key, each bound by a forger of the ECDSA key, proves nothing; a verifier that refuses everything stops proofs until
/// the timelock repoints; an epoch a promotion began proves under the promoted standby key pair's ML-DSA-65 key alone.
contract FaultProofPqTest is LivenessTest {
    bytes internal constant FORGED = "not an ML-DSA-65 signature";

    FaultProof internal faults;

    function setUp() public {
        _deployLiveness();
        faults = new FaultProof(vault, BOND_BURN_BPS);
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

    /// @dev `head` with the ML-DSA half `pq` and the vault's current signer's ECDSA half bound to it.
    function _signed(LogHeads.HeadV2 memory head, bytes memory pq) internal view returns (FaultProof.Evidence memory) {
        return _ev(head, _signWith(head, _signerKey(), pq), pq);
    }

    function test_aFaultIsProvenWithBothHalvesOfBothHeads() public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        FaultProof.Evidence memory first = _signed(a, _pqSign(a));
        FaultProof.Evidence memory second = _signed(b, _pqSign(b));
        vm.expectEmit(address(faults));
        emit FaultProof.FaultProven(alice, turn, a.position, 1, a.seq);
        assertEq(faults.prove(1, first, second), alice);
    }

    function test_eitherHeadsBadMlDsaHalfProvesNothing() public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        (FaultProof.Evidence memory first, FaultProof.Evidence memory second) =
            (_signed(a, _pqSign(a)), _signed(b, _pqSign(b)));
        // Forged, missing, the other head's, and under another epoch's key, each bound by a forger of the ECDSA key.
        bytes memory otherKey = pqSign(keccak256("another epoch's key"), _digestV2(a));
        bytes[4] memory refusedA = [FORGED, bytes(""), _pqSign(b), otherKey];
        bytes[4] memory refusedB = [FORGED, bytes(""), _pqSign(a), otherKey];
        for (uint256 i = 0; i < refusedA.length; ++i) {
            FaultProof.Evidence memory forgedA = _signed(a, refusedA[i]);
            FaultProof.Evidence memory forgedB = _signed(b, refusedB[i]);
            vm.expectRevert(FaultProof.InvalidPqSignature.selector);
            faults.prove(1, forgedA, second);
            vm.expectRevert(FaultProof.InvalidPqSignature.selector);
            faults.prove(1, first, forgedB);
        }
        // A head paired with another half than its ECDSA half binds fails that half.
        FaultProof.Evidence memory swapped = _ev(b, second.signature, first.pqSignature);
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faults.prove(1, first, swapped);
        assertFalse(faults.proven(turn, a.position));
        assertEq(faults.prove(1, first, second), alice);
    }

    /// The ECDSA halves are checked first: under a verifier that refuses everything, a head another key signed fails on
    /// its ECDSA half.
    function test_ecdsaIsCheckedBeforeMlDsa() public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        FaultProof.Evidence memory first = _signed(a, _pqSign(a));
        bytes memory pqB = _pqSign(b);
        bytes memory wrong = _signWith(b, uint256(keccak256("not the enclave")), pqB);
        _setPqVerifier(PqVerifier(address(new MockPqVerifier(0xffffffff))));
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faults.prove(1, first, _ev(b, wrong, pqB));
    }

    function test_aRefusingVerifierStopsProofsUntilTheTimelockRepoints() public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        FaultProof.Evidence memory first = _signed(a, _pqSign(a));
        FaultProof.Evidence memory second = _signed(b, _pqSign(b));
        _setPqVerifier(PqVerifier(address(new MockPqVerifier(0xffffffff))));
        vm.expectRevert(FaultProof.InvalidPqSignature.selector);
        faults.prove(1, first, second);
        _setPqVerifier(encodingPqVerifier());
        assertEq(faults.prove(1, first, second), alice);
    }

    /// An epoch a promotion began holds the promoted standby key pair: its two histories prove only with both halves,
    /// the ML-DSA-65 ones under that pair's key, never on their ECDSA halves alone.
    function test_aPromotedEpochProvesUnderTheStandbyPairAlone() public {
        _lapse();
        (uint64 promotedTurn, uint16 position) = schedule.promote();
        (address successor,) = schedule.revisionOf(promotedTurn, position, 0);
        assertEq(vault.signerPqAtEpoch(2), keccak256(_standbyPq(vault.checkpointSigner())));
        _post(_nextHead());
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        FaultProof.Evidence memory first = _signed(a, _pqSign(a));
        FaultProof.Evidence memory second = _signed(b, _pqSign(b));
        FaultProof.Evidence[3] memory forgedFirst = [_signed(a, FORGED), first, _signed(a, _pqSignAt(a, 1))];
        FaultProof.Evidence[3] memory forgedSecond = [second, _signed(b, ""), second];
        for (uint256 i = 0; i < 3; ++i) {
            vm.expectRevert(FaultProof.InvalidPqSignature.selector);
            faults.prove(2, forgedFirst[i], forgedSecond[i]);
        }
        assertEq(faults.prove(2, first, second), successor);
    }
}
