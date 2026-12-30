// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {BondBurn} from "../src/BondBurn.sol";
import {FaultProof} from "../src/FaultProof.sol";
import {LogHeads, hybridHeadDigest} from "../src/LogHeads.sol";
import {OperatorSchedule} from "../src/OperatorSchedule.sol";
import {Vault} from "../src/Vault.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {checkpointTerms} from "./helpers/CheckpointSigning.sol";
import {Vaults} from "./helpers/Vaults.sol";
import {BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";

/// `FaultProof.prove`: two heads of one signer epoch the assignment held office under, binding its turn,
/// position and release, that disagree at one seq name the assignment's member once; every other pair, a
/// pair across a promotion's signer change, and a pair under an epoch the assignment never held office
/// under, prove nothing. Covers a proof against a head `LogHeads` accepted, each refusal, a revision
/// index past the last or of another generation, a proof's gas after 300 release moves, the outgoing
/// epoch's fault proven after a promotion, the keys of the epochs before and after an assignment's
/// office, an epoch the timelock installs during it, a schedule over another vault, and fuzzes which
/// pairs and epochs prove.
contract FaultProofTest is LivenessTest {
    FaultProof internal faults;
    address internal anyone = makeAddr("anyone");

    function setUp() public {
        _deployLiveness();
        faults = new FaultProof(vault, BOND_BURN_BPS);
        _startTurn();
        // Alice takes the turn: her first head binds her assignment under the vault's first epoch.
        _beat();
    }

    /// @dev Two heads at the next seq with different links, as a rolled-back log would have the enclave
    /// sign, each built as the node builds a live head.
    function _conflict() internal view returns (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) {
        a = _nextHead();
        b = _nextHead();
        b.link = keccak256(abi.encode("rolled back", a.seq));
        b.signedAt = a.signedAt + 1;
    }

    function _prove(LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) internal returns (address) {
        vm.prank(anyone);
        return faults.prove(vault.signerEpoch(), _ev(a, _sign(a, _signerKey())), _ev(b, _sign(b, _signerKey())));
    }

    function _expectRevert(bytes memory reason, LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) internal {
        bytes memory sigA = _sign(a, _signerKey());
        bytes memory sigB = _sign(b, _signerKey());
        uint64 epoch = vault.signerEpoch();
        vm.expectRevert(reason);
        faults.prove(epoch, _ev(a, sigA), _ev(b, sigB));
    }

    function test_TheBurnShareRunsFromOneBasisPointToOneShortOfTheWhole() public {
        assertEq(faults.bondBurnBps(), BOND_BURN_BPS);
        vm.expectRevert(abi.encodeWithSelector(BondBurn.InvalidBondBurn.selector, 0));
        new FaultProof(vault, 0);
        vm.expectRevert(abi.encodeWithSelector(BondBurn.InvalidBondBurn.selector, 10_000));
        new FaultProof(vault, 10_000);
        assertEq(new FaultProof(vault, 1).bondBurnBps(), 1);
        assertEq(new FaultProof(vault, 9_999).bondBurnBps(), 9_999);
    }

    function test_TwoHeadsDisagreeingAtOneSeqNameTheTurnsMemberOnce() public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        vm.expectEmit(address(faults));
        emit FaultProof.FaultProven(alice, turn, a.position, vault.signerEpoch(), a.seq);
        assertEq(_prove(a, b), alice);
        assertTrue(faults.proven(turn, a.position));

        // The same pair, or another conflict of the same assignment, proves nothing more.
        (LogHeads.HeadV2 memory c, LogHeads.HeadV2 memory d) = _conflict();
        (c.seq, d.seq) = (a.seq + 7, a.seq + 7);
        _expectRevert(abi.encodeWithSelector(FaultProof.AlreadyProven.selector, turn, a.position), c, d);
        _expectRevert(abi.encodeWithSelector(FaultProof.AlreadyProven.selector, turn, a.position), a, b);
    }

    function test_AHeadTheLogHeadsContractAcceptsIsOneTheProofReads() public {
        // The two contracts build one digest: a posted head and its rolled-back twin prove the fault.
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        _post(a);
        assertEq(_prove(a, b), alice);
    }

    function test_HeadsThatAgreeOrNameDifferentSeqsProveNothing() public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        LogHeads.HeadV2 memory same = abi.decode(abi.encode(a), (LogHeads.HeadV2));
        same.signedAt = a.signedAt + 5;
        _expectRevert(abi.encodeWithSelector(FaultProof.NotConflicting.selector), a, same);
        b.seq = a.seq + 1;
        _expectRevert(abi.encodeWithSelector(FaultProof.NotConflicting.selector), a, b);
    }

    function test_HeadsNamingDifferentAssignmentsOrReleasesProveNothing() public {
        bytes memory different = abi.encodeWithSelector(FaultProof.DifferentAssignment.selector);
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        b.turn = a.turn + 1;
        _expectRevert(different, a, b);
        (a, b) = _conflict();
        b.position = a.position + 1;
        _expectRevert(different, a, b);
        (a, b) = _conflict();
        b.release = keccak256("another release");
        _expectRevert(different, a, b);
    }

    function test_AReleaseOrGenerationTheAssignmentNeverHadProvesNothing() public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        bytes32 other = keccak256("another release");
        (a.release, b.release) = (other, other);
        _expectRevert(abi.encodeWithSelector(FaultProof.ReleaseNotAssigned.selector, other, a.generation), a, b);
        (a, b) = _conflict();
        b.generation = a.generation + 1;
        _expectRevert(abi.encodeWithSelector(FaultProof.ReleaseNotAssigned.selector, b.release, b.generation), a, b);
    }

    function test_ARevisionIndexPastTheLastOrOfAnotherGenerationProvesNothing() public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        bytes memory sigA = _sign(a, _signerKey());
        bytes memory sigB = _sign(b, _signerKey());
        uint64 epoch = vault.signerEpoch();
        bytes memory refused = abi.encodeWithSelector(FaultProof.ReleaseNotAssigned.selector, b.release, b.generation);
        vm.expectRevert(refused);
        faults.prove(epoch, _ev(a, sigA), FaultProof.Evidence(b, sigB, UNCHECKED_PQ, 1));
        // A release move adds a revision in a new generation; a head of the first names index 0, not 1.
        _moveRelease(alice, 200, 0);
        (, OperatorSchedule.Revision[] memory revisions) = _assignmentOf(turn, a.position);
        assertEq(revisions.length, 2);
        vm.expectRevert(refused);
        faults.prove(epoch, _ev(a, sigA), FaultProof.Evidence(b, sigB, UNCHECKED_PQ, 1));
    }

    function test_ARevisionPastTheLastMatchesNoHead() public {
        // Past the last revision the schedule answers zeros, which even a head of no release cannot match.
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        (a.release, a.generation, b.release, b.generation) = (bytes32(0), 0, bytes32(0), 0);
        FaultProof.Evidence memory first = FaultProof.Evidence(a, _sign(a, _signerKey()), UNCHECKED_PQ, 9);
        FaultProof.Evidence memory second = FaultProof.Evidence(b, _sign(b, _signerKey()), UNCHECKED_PQ, 9);
        uint64 epoch = vault.signerEpoch();
        vm.expectRevert(abi.encodeWithSelector(FaultProof.ReleaseNotAssigned.selector, bytes32(0), uint64(0)));
        faults.prove(epoch, first, second);
    }

    /// A proof costs about 120k gas, and its input record of `FaultProven` about 70k more, the first record's three new
    /// words here: held under 230k after 300 revisions.
    function test_AProofCostsTheSameHoweverManyRevisionsTheMemberAdds() public {
        // The member moves to its own release again and again, each move a revision of the turn.
        for (uint256 i = 0; i < 300; ++i) {
            _moveRelease(alice, 200, i);
        }
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        (, OperatorSchedule.Revision[] memory revisions) = _assignmentOf(turn, a.position);
        assertEq(revisions.length, 301);
        assertEq(revisions[300].generation, a.generation);
        bytes memory sigA = _sign(a, _signerKey());
        bytes memory sigB = _sign(b, _signerKey());
        uint64 epoch = vault.signerEpoch();
        uint256 before = gasleft();
        faults.prove(
            epoch, FaultProof.Evidence(a, sigA, UNCHECKED_PQ, 300), FaultProof.Evidence(b, sigB, UNCHECKED_PQ, 300)
        );
        assertLt(before - gasleft(), 230_000, "a proof reads one revision per head");
    }

    function test_AnUnassignedPositionProvesNothing() public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        (a.position, b.position) = (9, 9);
        _expectRevert(abi.encodeWithSelector(FaultProof.NoAssignment.selector, turn, uint16(9)), a, b);
    }

    function test_AHeadSignedByAnotherKeyOrEpochProvesNothing() public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        uint64 epoch = vault.signerEpoch();
        bytes memory sigA = _sign(a, _signerKey());
        bytes memory forged = _sign(b, uint256(keccak256("not the enclave")));
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faults.prove(epoch, _ev(a, sigA), _ev(b, forged));
        // Both signed by the epoch's key, but claimed for an epoch the digest does not bind.
        bytes memory sigB = _sign(b, _signerKey());
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faults.prove(epoch + 1, _ev(a, sigA), _ev(b, sigB));
        vm.expectRevert(abi.encodeWithSelector(ECDSA.ECDSAInvalidSignatureLength.selector, uint256(3)));
        faults.prove(epoch, _ev(a, hex"010203"), _ev(b, sigB));
    }

    function test_APairAcrossAPromotionsSignerChangeProvesNothing() public {
        // The outgoing epoch's head, then a promotion: the new epoch's key signs a different link at
        // the same seq for the promoted assignment, the history the promotion discarded.
        LogHeads.HeadV2 memory before = _beat();
        uint64 outgoing = vault.signerEpoch();
        uint256 outgoingKey = _signerKey();
        _lapse();
        (uint64 promotedTurn, uint16 position) = schedule.promote();
        assertEq(promotedTurn, turn);
        uint64 promotedEpoch = vault.signerEpoch();
        assertEq(promotedEpoch, outgoing + 1);
        LogHeads.HeadV2 memory after_ = abi.decode(abi.encode(before), (LogHeads.HeadV2));
        after_.link = keccak256("the promoted member's history");
        (after_.position, after_.generation) = (position, schedule.turnOf(turn).generation);
        after_.release = registry.candidateOf(schedule.turnOf(turn).candidate).release;

        // Neither epoch's key signed both: under either epoch one signature fails.
        bytes memory sigBefore = _signAt(before, outgoingKey, outgoing);
        bytes memory sigAfter = _signAt(after_, _signerKey(), promotedEpoch);
        vm.expectRevert(FaultProof.DifferentAssignment.selector);
        faults.prove(outgoing, _ev(before, sigBefore), _ev(after_, sigAfter));
        after_.position = before.position;
        after_.release = before.release;
        after_.generation = before.generation;
        sigAfter = _signAt(after_, _signerKey(), promotedEpoch);
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faults.prove(outgoing, _ev(before, sigBefore), _ev(after_, sigAfter));
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faults.prove(promotedEpoch, _ev(before, sigBefore), _ev(after_, sigAfter));
    }

    function test_TheOutgoingEpochsFaultStaysProvableAfterAPromotion() public {
        // A fault signed before the promotion is still the outgoing assignment's, under its own epoch.
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        uint64 outgoing = vault.signerEpoch();
        bytes memory sigA = _sign(a, _signerKey());
        bytes memory sigB = _sign(b, _signerKey());
        _post(a);
        _lapse();
        schedule.promote();
        assertEq(faults.prove(outgoing, _ev(a, sigA), _ev(b, sigB)), alice);
    }

    function test_AKeyOfAnEpochBeforeTheAssignmentTookOfficeNamesNoOne() public {
        // The outgoing epoch's key signs two histories for the assignment a promotion makes, which holds
        // office only under the epoch the promotion starts.
        uint64 outgoing = vault.signerEpoch();
        uint256 outgoingKey = _signerKey();
        (uint64 promotedTurn, uint16 position, address successor) = _promote();
        _beat();
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        assertEq(a.position, position);
        bytes memory sigA = _signAt(a, outgoingKey, outgoing);
        bytes memory sigB = _signAt(b, outgoingKey, outgoing);
        vm.expectRevert(abi.encodeWithSelector(FaultProof.EpochNotBound.selector, outgoing, promotedTurn, position));
        faults.prove(outgoing, _ev(a, sigA), _ev(b, sigB));
        assertFalse(logHeads.boundUnder(promotedTurn, position, outgoing));
        assertTrue(logHeads.boundUnder(promotedTurn, position, outgoing + 1));
        // Under the epoch it holds office under, its own two histories name the promoted member.
        assertEq(_prove(a, b), successor);
    }

    function test_AKeyOfAnEpochAfterTheAssignmentLeftOfficeNamesNoOne() public {
        // Two histories for alice's assignment, signed by the key a promotion past her installs.
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        uint64 outgoing = vault.signerEpoch();
        uint256 outgoingKey = _signerKey();
        _promote();
        uint64 promoted = vault.signerEpoch();
        // A head of the new epoch binding her superseded assignment lands as a heartbeat but records nothing.
        LogHeads.HeadV2 memory stale = _nextHead();
        (stale.position, stale.release, stale.generation) = (a.position, a.release, a.generation);
        _post(stale);
        assertFalse(logHeads.boundUnder(turn, a.position, promoted));
        bytes memory sigA = _signAt(a, _signerKey(), promoted);
        bytes memory sigB = _signAt(b, _signerKey(), promoted);
        vm.expectRevert(abi.encodeWithSelector(FaultProof.EpochNotBound.selector, promoted, turn, a.position));
        faults.prove(promoted, _ev(a, sigA), _ev(b, sigB));
        // Under the epoch she held office under, the outgoing key's two histories name her.
        sigA = _signAt(a, outgoingKey, outgoing);
        sigB = _signAt(b, outgoingKey, outgoing);
        assertEq(faults.prove(outgoing, _ev(a, sigA), _ev(b, sigB)), alice);
    }

    function test_AnEpochTheTimelockInstallsDuringAnAssignmentBindsItOnceItsHeadLands() public {
        // Alice registers a new enclave, and the timelock installs it while her assignment holds the turn.
        uint256 enclaveKey = uint256(keccak256("alice's next enclave"));
        address enclave = vm.addr(enclaveKey);
        privateKeyOf[enclave] = enclaveKey;
        vm.prank(alice);
        registry.setEnclave(enclave);
        vm.prank(address(governance));
        vault.setSigner(enclave, TEST_PQ_KEY);
        uint64 installed = vault.signerEpoch();
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        _expectRevert(abi.encodeWithSelector(FaultProof.EpochNotBound.selector, installed, turn, a.position), a, b);
        // Her first head under the new epoch binds the assignment under it too.
        _beat();
        assertTrue(logHeads.boundUnder(turn, a.position, installed - 1));
        assertTrue(logHeads.boundUnder(turn, a.position, installed));
        (a, b) = _conflict();
        assertEq(_prove(a, b), alice);
    }

    function test_AScheduleOverAnotherVaultProvesNothing() public {
        // A vault whose registry names a schedule over another vault, whose epochs share its numbers.
        Vault other = Vaults.deploy(
            new MockUSDC(),
            vault.checkpointSigner(),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            7 days,
            3 days,
            1 days,
            checkpointTerms(),
            new address[](0)
        );
        vm.prank(address(governance));
        other.setRegistry(address(registry));
        FaultProof unbound = new FaultProof(other, BOND_BURN_BPS);
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        bytes memory sigA = _signAt(a, _signerKey(), 1, address(other));
        bytes memory sigB = _signAt(b, _signerKey(), 1, address(other));
        vm.expectRevert(FaultProof.NoSchedule.selector);
        unbound.prove(1, _ev(a, sigA), _ev(b, sigB));
        // The schedule's log heads record the assignment under their own vault's epoch 1.
        assertTrue(logHeads.boundUnder(turn, a.position, 1));
    }

    function test_NoScheduleProvesNothing() public {
        // A vault with no registry has no assignments to name.
        Vault bare = Vaults.deploy(
            new MockUSDC(),
            vault.checkpointSigner(),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            7 days,
            3 days,
            1 days,
            checkpointTerms(),
            new address[](0)
        );
        FaultProof unbound = new FaultProof(bare, BOND_BURN_BPS);
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        bytes memory sigA = _signAt(a, _signerKey(), 1, address(bare));
        bytes memory sigB = _signAt(b, _signerKey(), 1, address(bare));
        vm.expectRevert(FaultProof.NoSchedule.selector);
        unbound.prove(1, _ev(a, sigA), _ev(b, sigB));
    }

    function testFuzz_OnlyAConflictAtOneSeqOfOneAssignmentProves(
        uint64 seqShift,
        bytes32 linkB,
        uint64 turnShift,
        uint16 positionShift
    ) public {
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        b.seq = a.seq + (seqShift % 3);
        b.link = linkB;
        b.turn = a.turn + (turnShift % 2);
        b.position = a.position + (positionShift % 2);
        bool conflicting = b.seq == a.seq && b.link != a.link;
        bool sameAssignment = b.turn == a.turn && b.position == a.position;
        if (!conflicting) {
            _expectRevert(abi.encodeWithSelector(FaultProof.NotConflicting.selector), a, b);
        } else if (!sameAssignment) {
            _expectRevert(abi.encodeWithSelector(FaultProof.DifferentAssignment.selector), a, b);
        } else {
            assertEq(_prove(a, b), alice);
        }
    }

    function testFuzz_OnlyAnEpochTheAssignmentHeldOfficeUnderProves(bool alices, bool outgoingKey) public {
        // Alice held office under the first epoch, and the member a promotion past her under the next.
        (LogHeads.HeadV2 memory a, LogHeads.HeadV2 memory b) = _conflict();
        uint64 outgoing = vault.signerEpoch();
        uint256 aliceKey = _signerKey();
        (,, address successor) = _promote();
        _beat();
        if (!alices) (a, b) = _conflict();
        (uint64 epoch, uint256 key) = outgoingKey ? (outgoing, aliceKey) : (outgoing + 1, _signerKey());
        bytes memory sigA = _signAt(a, key, epoch);
        bytes memory sigB = _signAt(b, key, epoch);
        if (alices == outgoingKey) {
            assertEq(faults.prove(epoch, _ev(a, sigA), _ev(b, sigB)), alices ? alice : successor);
        } else {
            vm.expectRevert(abi.encodeWithSelector(FaultProof.EpochNotBound.selector, epoch, a.turn, a.position));
            faults.prove(epoch, _ev(a, sigA), _ev(b, sigB));
        }
    }

    /// @dev Lapses alice's heads until a promotion falls due and promotes, returning the promoted turn,
    /// position and member.
    function _promote() internal returns (uint64 promotedTurn, uint16 position, address successor) {
        _lapse();
        (promotedTurn, position) = schedule.promote();
        (successor,) = schedule.revisionOf(promotedTurn, position, 0);
        assertTrue(successor != alice && successor != address(0));
    }

    /// @dev `head` with `signature`, naming the assignment's first revision, a draw's.
    function _ev(LogHeads.HeadV2 memory head, bytes memory signature)
        internal
        pure
        returns (FaultProof.Evidence memory)
    {
        return FaultProof.Evidence(head, signature, UNCHECKED_PQ, 0);
    }

    /// @dev `head` signed by `key` under `epoch` of this test's vault.
    function _signAt(LogHeads.HeadV2 memory head, uint256 key, uint64 epoch) internal view returns (bytes memory) {
        return _signAt(head, key, epoch, address(vault));
    }

    /// @dev `head` signed by `key` under `epoch` of `target`, built by hand as the node builds it.
    function _signAt(LogHeads.HeadV2 memory head, uint256 key, uint64 epoch, address target)
        internal
        view
        returns (bytes memory)
    {
        bytes32 digest = keccak256(
            bytes.concat(
                abi.encodePacked(
                    "engine.log-head.v2",
                    uint64(block.chainid),
                    target,
                    epoch,
                    head.seq,
                    head.link,
                    head.parentSeq,
                    head.parentLink,
                    head.turn
                ),
                abi.encodePacked(
                    head.position,
                    head.release,
                    head.generation,
                    head.stamp,
                    head.signedAt,
                    head.hold,
                    head.confirmer,
                    head.blockNumber,
                    head.blockHash
                )
            )
        );
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(key, hybridHeadDigest(digest, keccak256(UNCHECKED_PQ)));
        return abi.encodePacked(r, s, v);
    }
}

/// Pairs one member's own actions put out of the proof's reach, as `docs/security-model.md` states it: a proof needs
/// two heads binding the same turn, position and release, and heads of different assignments prove
/// nothing. Both pairs below are one member's, under one signer epoch.
contract FaultProofLimitsTest is LivenessTest {
    function setUp() public {
        _deployLiveness();
    }

    /// Alice's enclave signs a head at seq `s`; she moves her candidacy to another approved release,
    /// whose enclave takes the keys and signs another link at `s`. Both heads bind her one assignment
    /// of the turn, each a revision the schedule recorded for it, and no proof convicts her.
    function test_AReleaseMoveBetweenTwoHistoriesIsNotProvable() public {
        _startTurn();
        _beat();
        FaultProof faults = new FaultProof(vault, BOND_BURN_BPS);
        LogHeads.HeadV2 memory a = _nextHead();
        bytes memory sigA = _sign(a, _signerKey());
        vm.prank(address(governance));
        registry.setReleaseApproval(alice, _digest(77), CONFIG, true);
        vm.prank(alice);
        registry.setRelease(_digest(77), CONFIG);
        LogHeads.HeadV2 memory b = _nextHead();
        b.link = keccak256("the second history");
        bytes memory sigB = _sign(b, _signerKey());
        assertEq(a.seq, b.seq);
        assertEq(a.turn, b.turn);
        assertEq(a.position, b.position);
        assertTrue(a.release != b.release && a.generation != b.generation);
        (address memberA,) = schedule.revisionOf(a.turn, a.position, 0);
        (address memberB, OperatorSchedule.Revision memory moved) = schedule.revisionOf(b.turn, b.position, 1);
        assertEq(memberA, alice);
        assertEq(memberB, alice);
        assertEq(moved.release, b.release);
        uint64 epoch = vault.signerEpoch();
        vm.expectRevert(FaultProof.DifferentAssignment.selector);
        faults.prove(
            epoch, FaultProof.Evidence(a, sigA, UNCHECKED_PQ, 0), FaultProof.Evidence(b, sigB, UNCHECKED_PQ, 1)
        );
    }

    /// Alice is drawn for two turns in a row, so her enclave keeps the keys in one generation. A head at
    /// seq `s` signed before the boundary binds the first turn; after a rollback, the head at `s` signed
    /// after it binds the second. One member, release, generation and signer epoch, two histories: no
    /// proof convicts her.
    function test_ARollbackAcrossAMembersOwnBoundaryIsNotProvable() public {
        address[] memory members = new address[](2);
        uint256[] memory stakes = new uint256[](2);
        (members[0], members[1], stakes[0], stakes[1]) = (alice, bob, 40_000e18, 30_000e18);
        setId = _rotate(members, stakes);
        turn = _nextTurn() + 1;
        _relayPicking(turn, setId, alice);
        _relayPicking(turn + 1, setId, alice);
        _draw(turn);
        vm.warp(schedule.boundary(turn));
        _beat();
        _draw(turn + 1);
        FaultProof faults = new FaultProof(vault, BOND_BURN_BPS);
        vm.warp(schedule.boundary(turn + 1) - 5);
        LogHeads.HeadV2 memory a = _nextHead();
        bytes memory sigA = _sign(a, _signerKey());
        vm.warp(schedule.boundary(turn + 1) + 5);
        LogHeads.HeadV2 memory b = _nextHead();
        b.link = keccak256("the second history");
        bytes memory sigB = _sign(b, _signerKey());
        assertEq(a.seq, b.seq);
        assertEq(a.release, b.release);
        assertEq(a.generation, b.generation, "the repeat turn continues the generation");
        assertEq(b.turn, a.turn + 1);
        assertEq(schedule.turnOf(a.turn).candidate, alice);
        assertEq(schedule.turnOf(b.turn).candidate, alice);
        uint64 epoch = vault.signerEpoch();
        vm.expectRevert(FaultProof.DifferentAssignment.selector);
        faults.prove(
            epoch, FaultProof.Evidence(a, sigA, UNCHECKED_PQ, 0), FaultProof.Evidence(b, sigB, UNCHECKED_PQ, 0)
        );
    }
}
