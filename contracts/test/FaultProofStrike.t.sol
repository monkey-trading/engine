// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {FaultProof} from "../src/FaultProof.sol";
import {LogHeads, hybridHeadDigest} from "../src/LogHeads.sol";
import {OperatorSchedule} from "../src/OperatorSchedule.sol";
import {Staking} from "../src/Staking.sol";
import {Vault} from "../src/Vault.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {checkpointDigestOf, nextCheckpoint} from "./helpers/CheckpointSigning.sol";
import {pqSign} from "./mocks/MockPqVerifier.sol";

/// `FaultProof.strike`: two artefacts of one signer epoch at one seq that cannot both be true strike the epoch, for
/// each kind of conflict it accepts, and nothing else does; a conflict whose artefacts all carry both halves pays the
/// first prover committed to it from an earlier block the whole self-bond of the one member they name, and a copy, a
/// conflict with a seal, a later proof of the epoch and a conflict naming no single member pay nothing; a strike of
/// the epoch in force promotes at once, past its key holder, and the struck epoch's heads and vouches count for no
/// one.
contract FaultProofStrikeTest is LivenessTest {
    address internal prover = makeAddr("prover");
    address internal payee = makeAddr("payee");
    address internal copier = makeAddr("copier");
    CheckpointStore internal store;

    function setUp() public {
        _deployLiveness();
        store = vault.checkpointStore();
        _startTurn();
        // Alice takes the turn: her first head binds her assignment under the vault's first epoch.
        _beat();
    }

    // ── What conflicts ──

    function test_twoCheckpointsAtOneSeqWithAnotherRootPrefixOrSealLinkStrike() public {
        for (uint256 field = 0; field < 3; ++field) {
            setUp();
            CheckpointStore.Checkpoint memory a = _checkpoint(40, "root");
            CheckpointStore.Checkpoint memory b = _checkpoint(40, "root");
            if (field == 0) b.root = keccak256("another root");
            if (field == 1) b.prefix = keccak256("another prefix");
            if (field == 2) b.sealLink = keccak256("another seal link");
            (uint64 epoch, address member,) = faultProof.strike(_signed(a), _signed(b), address(0));
            assertEq(epoch, 1);
            assertEq(member, alice, "both name her assignment");
            assertTrue(store.epochStruck(1));
        }
    }

    function test_aCheckpointTheVaultHoldsConflictsWithASignedOneAtItsSeq() public {
        _post(40, "posted");
        CheckpointStore.Checkpoint memory other = _checkpoint(40, "another history");
        (FaultProof.Artefact memory held, FaultProof.Artefact memory signed) = (_posted(40), _signed(other));
        address signer = vault.signerAtEpoch(1);
        vm.expectEmit(address(store));
        emit CheckpointStore.CheckpointsStruck(1, address(faultProof), signer, 40, 1, false, 0, true);
        (, address member,) = faultProof.strike(held, signed, address(0));
        assertEq(member, alice);
        assertFalse(store.hasCheckpointAt(40), "the posted checkpoint is struck");
    }

    function test_aCheckpointAndAHeadAtOneSeqWithAnotherPrefixStrike() public {
        CheckpointStore.Checkpoint memory c = _checkpoint(40, "root");
        LogHeads.HeadV2 memory head = _headAt(40, keccak256("another prefix"));
        (, address member,) = faultProof.strike(_signed(c), _v2(head), address(0));
        assertEq(member, alice);
        setUp();
        c = _checkpoint(40, "root");
        faultProof.strike(_signed(c), _v1(1, 40, keccak256("another prefix")), address(0));
        assertTrue(store.epochStruck(1));
    }

    function test_twoHeadsAtOneSeqWithDifferentLinksStrikeWhateverAssignmentTheyBind() public {
        LogHeads.HeadV2 memory a = _headAt(40, keccak256("one"));
        LogHeads.HeadV2 memory b = _headAt(40, keccak256("two"));
        // Another turn's assignment: two members, so the proof names none, and strikes all the same.
        (b.turn, b.position) = (turn + 7, 3);
        (, address member,) = faultProof.strike(_v2(a), _v2(b), address(0));
        assertEq(member, address(0));
        assertTrue(store.epochStruck(1));
        setUp();
        faultProof.strike(_v1(1, 40, keccak256("one")), _v2(_headAt(40, keccak256("two"))), address(0));
        assertTrue(store.epochStruck(1));
    }

    function test_aCheckpointAndASealOrTwoSealsAtOneSeqWithAnotherLinkStrike() public {
        CheckpointStore.Checkpoint memory c = _checkpoint(40, "root");
        (, address member,) = faultProof.strike(_signed(c), _seal(40, 1, keccak256("another seal link")), address(0));
        assertEq(member, address(0), "a seal carries ECDSA alone: the proof names no one to pay");
        assertTrue(store.epochStruck(1));
        setUp();
        faultProof.strike(_seal(40, 1, keccak256("one")), _seal(40, 1, keccak256("two")), address(0));
        assertTrue(store.epochStruck(1));
    }

    function test_aSealIsNeverComparedWithAPrefix() public {
        FaultProof.Artefact memory seal = _seal(40, 1, keccak256("a link"));
        FaultProof.Artefact memory head = _v2(_headAt(40, keccak256("a prefix")));
        vm.expectRevert(FaultProof.NotConflicting.selector);
        faultProof.strike(seal, head, address(0));
        vm.expectRevert(FaultProof.NotConflicting.selector);
        faultProof.strike(head, seal, address(0));
    }

    function test_agreeingArtefactsOrOnesAtAnotherSeqOrEpochProveNothing() public {
        CheckpointStore.Checkpoint memory a = _checkpoint(40, "root");
        CheckpointStore.Checkpoint memory same = _checkpoint(40, "root");
        same.parentSeq = 39;
        CheckpointStore.Checkpoint memory later = _checkpoint(41, "another root");
        FaultProof.Artefact memory first = _signed(a);
        // Another parent alone, a head agreeing on the prefix, a seal on the seal link, and another seq.
        FaultProof.Artefact[4] memory agreeing =
            [_signed(same), _v2(_headAt(40, a.prefix)), _seal(40, 1, a.sealLink), _signed(later)];
        for (uint256 i = 0; i < agreeing.length; ++i) {
            vm.expectRevert(FaultProof.NotConflicting.selector);
            faultProof.strike(first, agreeing[i], address(0));
        }
        // Seals of two epochs conflict with nothing, whichever epoch's key signs.
        FaultProof.Artefact memory early = _seal(40, 1, keccak256("one"));
        _lapse();
        schedule.promote();
        FaultProof.Artefact memory late = _seal(40, 2, keccak256("two"));
        vm.expectRevert(FaultProof.NotConflicting.selector);
        faultProof.strike(early, late, address(0));
        assertFalse(store.epochStruck(1) || store.epochStruck(2));
    }

    function test_anArtefactNotSignedByItsEpochsSignerProvesNothing() public {
        CheckpointStore.Checkpoint memory a = _checkpoint(40, "root");
        CheckpointStore.Checkpoint memory b = _checkpoint(40, "another root");
        uint256 stranger = uint256(keccak256("not the enclave"));
        FaultProof.Artefact memory signed = _signed(a);
        FaultProof.Artefact memory forged = _signedBy(b, stranger);
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faultProof.strike(signed, forged, address(0));
        FaultProof.Artefact memory seal = _seal(40, 1, keccak256("one"));
        FaultProof.Artefact memory forgedSeal = _sealBy(40, 1, keccak256("two"), stranger);
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faultProof.strike(seal, forgedSeal, address(0));
        // Signed by the epoch's key but claimed for an epoch the vault has not begun.
        FaultProof.Artefact memory early = _seal(40, 2, keccak256("one"));
        FaultProof.Artefact memory late = _seal(40, 2, keccak256("two"));
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faultProof.strike(early, late, address(0));
        FaultProof.Artefact memory unposted = _posted(40);
        FaultProof.Artefact memory other = _signed(b);
        vm.expectRevert(abi.encodeWithSelector(FaultProof.NotPosted.selector, uint64(40)));
        faultProof.strike(unposted, other, address(0));
    }

    function test_aCheckpointOrHeadWithABadMlDsaHalfProvesNothing() public {
        _checkPq();
        CheckpointStore.Checkpoint memory a = _checkpoint(40, "root");
        CheckpointStore.Checkpoint memory b = _checkpoint(40, "another root");
        FaultProof.Artefact memory good = _signed(a);
        good.pqSignature = _pqOfCheckpoint(a);
        FaultProof.Artefact memory forged = _signed(b);
        forged.pqSignature = "not an ML-DSA-65 signature";
        vm.expectRevert(FaultProof.InvalidPqSignature.selector);
        faultProof.strike(good, forged, address(0));
        // A head whose ECDSA half binds a forged ML-DSA half.
        LogHeads.HeadV2 memory head = _headAt(40, keccak256("another prefix"));
        FaultProof.Artefact memory forgedHead = _v2(head);
        vm.expectRevert(FaultProof.InvalidPqSignature.selector);
        faultProof.strike(good, forgedHead, address(0));
        forged.pqSignature = _pqOfCheckpoint(b);
        faultProof.strike(good, forged, address(0));
        assertTrue(store.epochStruck(1));
    }

    function test_onlyAContractTheVaultNamesStrikes() public {
        FaultProof unnamed = new FaultProof(vault);
        CheckpointStore.Checkpoint memory a = _checkpoint(40, "root");
        CheckpointStore.Checkpoint memory b = _checkpoint(40, "another root");
        FaultProof.Artefact memory first = _signed(a);
        FaultProof.Artefact memory second = _signed(b);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.NotDisputeContract.selector, address(unnamed)));
        unnamed.strike(first, second, address(0));
    }

    // ── Who is paid ──

    function test_theFirstCommittedProofTakesTheMembersWholeBond() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        _commit(a, b, payee);
        uint256 bond = staking.lockedBond(alice);
        assertEq(bond, MIN_BOND);
        vm.expectEmit(address(faultProof));
        emit FaultProof.EquivocationProven(
            1, 40, prover, FaultProof.Kind.Checkpoint, FaultProof.Kind.HeadV2, true, alice, payee, bond
        );
        vm.prank(prover);
        (, address member, uint256 taken) = faultProof.strike(a, b, payee);
        assertEq(member, alice);
        assertEq(taken, bond);
        assertEq(monkey.balanceOf(payee), bond);
        assertEq(staking.lockedBond(alice), 0, "the whole bond");
        assertTrue(faultProof.paid(1));
        assertEq(faultProof.strikes(1), 1);
        assertFalse(registry.isEligible(alice), "slashed below the minimum, she stops qualifying");
    }

    function test_aProofWithNoEarlierCommitmentStrikesAndLeavesThePaymentOpen() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        // No commitment, then one made in the same block: neither pays.
        (,, uint256 taken) = faultProof.strike(a, b, payee);
        assertEq(taken, 0);
        faultProof.commit(faultProof.commitmentOf(a, b, payee));
        (,, taken) = faultProof.strike(a, b, payee);
        assertEq(taken, 0);
        assertFalse(faultProof.paid(1));
        assertEq(staking.lockedBond(alice), MIN_BOND);
        assertTrue(store.epochStruck(1), "the strike does not wait for a commitment");
        // From a later block the commitment pays.
        vm.roll(block.number + 1);
        (,, taken) = faultProof.strike(a, b, payee);
        assertEq(taken, MIN_BOND);
        assertEq(faultProof.strikes(1), 3);
    }

    /// @notice A copy of a committed proof, sent first by another account under its own recipient, pays nothing, and
    /// a copy naming the committed recipient pays that recipient.
    function test_aCopiedProofPaysOnlyTheEarlierCommitment() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        _commit(a, b, payee);
        // The copier sees the proof and commits to it with its own recipient, too late to pay.
        vm.startPrank(copier);
        faultProof.commit(faultProof.commitmentOf(a, b, copier));
        (,, uint256 taken) = faultProof.strike(a, b, copier);
        assertEq(taken, 0);
        assertEq(monkey.balanceOf(copier), 0);
        // Relaying the committed recipient pays that recipient, whoever sends it.
        (,, taken) = faultProof.strike(a, b, payee);
        vm.stopPrank();
        assertEq(taken, MIN_BOND);
        assertEq(monkey.balanceOf(payee), MIN_BOND);
        // The copier's own commitment, now from an earlier block, finds the epoch paid.
        vm.roll(block.number + 1);
        vm.prank(copier);
        (,, taken) = faultProof.strike(a, b, copier);
        assertEq(taken, 0);
        assertEq(monkey.balanceOf(copier), 0);
    }

    function test_aLaterProofOfAPaidEpochIsRecordedAndPaysNothing() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        _commit(a, b, payee);
        faultProof.strike(a, b, payee);
        CheckpointStore.Checkpoint memory c = _checkpoint(50, "root 50");
        CheckpointStore.Checkpoint memory d = _checkpoint(50, "another root 50");
        (FaultProof.Artefact memory x, FaultProof.Artefact memory y) = (_signed(c), _signed(d));
        _commit(x, y, copier);
        (,, uint256 taken) = faultProof.strike(x, y, copier);
        assertEq(taken, 0);
        assertEq(faultProof.strikes(1), 2, "recorded");
        assertEq(monkey.balanceOf(copier), 0);
    }

    function test_aConflictWithASealStrikesAndPausesAndPaysNothing() public {
        CheckpointStore.Checkpoint memory c = _checkpoint(40, "root");
        FaultProof.Artefact memory a = _signed(c);
        FaultProof.Artefact memory b = _seal(40, 1, keccak256("another seal link"));
        _commit(a, b, payee);
        (, address member, uint256 taken) = faultProof.strike(a, b, payee);
        assertEq(member, address(0));
        assertEq(taken, 0);
        assertFalse(faultProof.paid(1));
        assertEq(staking.lockedBond(alice), MIN_BOND, "no slash");
        assertTrue(store.strikePaused());
        assertEq(vault.checkpointSigner(), address(0));
    }

    function test_aConflictNamingNoSingleMemberWhoHeldOfficePaysNothing() public {
        // Two assignments of different members.
        CheckpointStore.Checkpoint memory a = _checkpoint(40, "root");
        CheckpointStore.Checkpoint memory b = _checkpoint(40, "another root");
        (b.turn, b.position) = (turn + 1, 0);
        _expectUnpaid(_signed(a), _signed(b));
        // An assignment that never held office under the epoch, or a revision that does not bind its release.
        setUp();
        (a, b) = (_checkpoint(40, "root"), _checkpoint(40, "another root"));
        (a.turn, b.turn) = (turn + 7, turn + 7);
        _expectUnpaid(_signed(a), _signed(b));
        setUp();
        (a, b) = (_checkpoint(40, "root"), _checkpoint(40, "another root"));
        FaultProof.Artefact memory wrong = _signed(b);
        wrong.revision = 5;
        _expectUnpaid(_signed(a), wrong);
        // Two v1 heads name no assignment at all.
        setUp();
        _expectUnpaid(_v1(1, 40, keccak256("one")), _v1(1, 40, keccak256("two")));
    }

    /// @notice One member under two assignments, as a release move or two turns in a row make, is one member: the
    /// strike pays her bond, where `prove` takes no fault of two assignments.
    function test_oneMembersTwoRevisionsAreOneMember() public {
        CheckpointStore.Checkpoint memory a = _checkpoint(40, "root");
        vm.prank(address(governance));
        registry.setReleaseApproval(alice, _digest(77), CONFIG, true);
        vm.prank(alice);
        registry.setRelease(_digest(77), CONFIG);
        CheckpointStore.Checkpoint memory b = _checkpoint(40, "another root");
        assertTrue(a.release != b.release && a.generation != b.generation);
        FaultProof.Artefact memory moved = _signed(b);
        moved.revision = 1;
        _commit(_signed(a), moved, payee);
        (, address member, uint256 taken) = faultProof.strike(_signed(a), moved, payee);
        assertEq(member, alice);
        assertEq(taken, MIN_BOND);
    }

    function test_aMemberWithNoBondLeftPaysNothingAndTheEpochIsPaid() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        // A dispute already took her bond.
        vm.prank(address(faultProof));
        staking.slashBond(alice, type(uint256).max, copier);
        _commit(a, b, payee);
        (, address member, uint256 taken) = faultProof.strike(a, b, payee);
        assertEq(member, alice);
        assertEq(taken, 0);
        assertTrue(faultProof.paid(1), "a key with no self-bond pays nothing, now or later");
    }

    function test_aSlashTheStakingContractRefusesLeavesTheEpochUnpaid() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        _commit(a, b, payee);
        vm.mockCallRevert(address(staking), abi.encodeWithSelector(Staking.slashBond.selector), "refused");
        (,, uint256 taken) = faultProof.strike(a, b, payee);
        assertEq(taken, 0);
        assertFalse(faultProof.paid(1));
        assertTrue(store.epochStruck(1));
        vm.clearMockedCalls();
        (,, taken) = faultProof.strike(a, b, payee);
        assertEq(taken, MIN_BOND);
    }

    // ── Promotion ──

    /// @notice Every standby key the struck epoch vouched for, directly or through the keys it vouched for, is passed
    /// over, so a strike of the epoch that vouched for every member's key leaves no one to promote.
    function test_noKeyTheStruckEpochVouchedForIsPromoted() public {
        address key = _freshStandbyKey();
        _registerStandby(carol, key, privateKeyOf[schedule.promotable(bob)]);
        (,,,, uint64 vouchedUnder) = schedule.standbyOf(carol);
        assertEq(vouchedUnder, 1, "a key a standby key vouched for inherits its epoch");
        assertTrue(schedule.promotable(bob) != address(0));
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        faultProof.strike(a, b, address(0));
        assertEq(schedule.promotable(bob), address(0));
        assertEq(schedule.promotable(carol), address(0));
        assertEq(vault.signerEpoch(), 1, "no promotion");
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.NoQualifiedPosition.selector, turn));
        schedule.promote();
    }

    /// @notice A strike of the epoch in force promotes at once, past its key holder, into an epoch whose head the
    /// promotion fixes none of, at the vault's latest checkpoint left.
    function test_aStrikeOfTheEpochInForcePromotesAtOncePastItsKeyHolder() public {
        _post(30, "past 30");
        vm.warp(block.timestamp + 1 hours);
        // A liveness promotion first, so the members' keys rest on an epoch the strike leaves.
        _lapse();
        schedule.promote();
        uint64 epoch = vault.signerEpoch();
        assertEq(epoch, 2);
        address holder = schedule.turnOf(turn).candidate;
        _beat();
        (address named,) = logHeads.keyHolder();
        assertEq(named, holder);
        _post(40, "forged 40");
        CheckpointStore.Checkpoint memory other = _checkpoint(40, "the real 40");
        vm.recordLogs();
        faultProof.strike(_posted(40), _signed(other), address(0));
        assertEq(vault.signerEpoch(), 3, "promoted in the strike");
        assertTrue(vault.checkpointSigner() != address(0));
        assertTrue(schedule.turnOf(turn).candidate != holder, "past the struck epoch's key holder");
        (OperatorSchedule.Assignment memory promoted,,) =
            schedule.assignmentHeadOf(turn, schedule.turnOf(turn).position);
        assertEq(promoted.signerEpoch, 3);
        assertEq(promoted.headSeq, 0, "no head of the struck epoch");
        assertEq(promoted.headLink, bytes32(0));
        assertEq(promoted.checkpointSeq, 30, "the latest checkpoint left");
        assertEq(promoted.checkpointRoot, keccak256(bytes("past 30")));
        assertTrue(store.strikePaused(), "until the new epoch's checkpoint passes its window");
    }

    function test_theStruckEpochsHeadsNameNoKeyHolder() public {
        // A fresh head of the epoch names its release's candidate; struck, the walk names where the epoch found the keys.
        _lapse();
        schedule.promote();
        LogHeads.HeadV2 memory head = _beat();
        assertTrue(logHeads.freshRelease() != 0);
        _registerStandby(alice);
        CheckpointStore.Checkpoint memory c = _checkpoint(head.seq, "root");
        c.prefix = keccak256("another prefix");
        vm.mockCallRevert(address(schedule), abi.encodeWithSelector(OperatorSchedule.promote.selector), "held");
        faultProof.strike(_signed(c), _v2(head), address(0));
        assertEq(logHeads.freshRelease(), bytes32(0));
        (,, bool struck) = logHeads.promotionHolder();
        assertTrue(struck);
        (,, uint64 checkpointSeq,) = logHeads.promotionAnchors(2);
        (uint64 headSeq,,,) = logHeads.promotionAnchors(2);
        assertEq(headSeq, 0);
        checkpointSeq;
    }

    /// @notice A strike that pauses the vault keeps gas for its promotion: with less left, it reverts, so no gas
    /// estimate lands it with the promotion starved; with enough, it lands.
    function test_aStrikeThatPausesKeepsGasForItsPromotion() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        (bool ok, bytes memory reason) =
            address(faultProof).call{gas: 1_000_000}(abi.encodeCall(FaultProof.strike, (a, b, address(0))));
        assertFalse(ok);
        assertEq(bytes4(reason), FaultProof.PromotionGasShort.selector);
        assertFalse(store.epochStruck(1), "the refused strike changed nothing");
        faultProof.strike{gas: 1_000_000 + faultProof.PROMOTION_GAS()}(a, b, address(0));
        assertTrue(store.epochStruck(1));
    }

    /// @notice The guardian's retirement leaves the promotion to its own due time, and the vault refuses it.
    function test_theGuardiansRetirementPromotesNoOne() public {
        vm.prank(multisig);
        vault.retireSigner();
        (uint64 dueAt) = schedule.promotionDueAt();
        assertGt(dueAt, block.timestamp);
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.PromotionNotDue.selector, dueAt));
        schedule.promote();
        _lapse();
        vm.expectRevert(Vault.NoSigner.selector);
        schedule.promote();
    }

    // ── Gas ──

    /// A strike of a signed checkpoint and a head with the vault's stand-in verifier, the vault retiring and pausing
    /// and the staking contract slashing: about 420k gas, held under 500k, before the two ML-DSA-65 verifications the
    /// pinned verifier adds, about 1.6M each, and the promotion's.
    function test_aPaidStrikeFitsInABlock() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        _commit(a, b, payee);
        vm.mockCallRevert(address(schedule), abi.encodeWithSelector(OperatorSchedule.promote.selector), "held");
        uint256 before = gasleft();
        faultProof.strike(a, b, payee);
        uint256 used = before - gasleft();
        emit log_named_uint("strike, gas", used);
        assertLt(used, 500_000);
    }

    // ── Helpers ──

    /// @dev A hybrid conflict naming alice: two signed checkpoints at seq 40 with different roots.
    function _hybridConflict() internal view returns (FaultProof.Artefact memory, FaultProof.Artefact memory) {
        return (_signed(_checkpoint(40, "root")), _v2(_headAt(40, keccak256("another prefix"))));
    }

    function _commit(FaultProof.Artefact memory a, FaultProof.Artefact memory b, address recipient) internal {
        faultProof.commit(faultProof.commitmentOf(a, b, recipient));
        vm.roll(block.number + 1);
    }

    function _expectUnpaid(FaultProof.Artefact memory a, FaultProof.Artefact memory b) internal {
        _commit(a, b, payee);
        (, address member, uint256 taken) = faultProof.strike(a, b, payee);
        assertEq(member, address(0));
        assertEq(taken, 0);
        assertFalse(faultProof.paid(1));
        assertEq(monkey.balanceOf(payee), 0);
    }

    /// @dev A checkpoint at `seq` with root `keccak256(label)` under the epoch in force, naming the turn in effect's
    /// current assignment as the enclave holding it signs it.
    function _checkpoint(uint64 seq, string memory label) internal view returns (CheckpointStore.Checkpoint memory c) {
        c = nextCheckpoint(vault, seq, keccak256(bytes(label)));
        LogHeads.HeadV2 memory head = _nextHead();
        (c.turn, c.position, c.release, c.generation) = (head.turn, head.position, head.release, head.generation);
        c.prefix = keccak256(abi.encode("prefix", seq));
        c.sealLink = keccak256(abi.encode("seal link", seq));
    }

    /// @dev Posts `_checkpoint(seq, label)` to the vault, signed by its signer.
    function _post(uint64 seq, string memory label) internal returns (CheckpointStore.Checkpoint memory c) {
        c = _checkpoint(seq, label);
        FaultProof.Artefact memory signed = _signed(c);
        store.postCheckpoint(c, signed.signature, signed.pqSignature);
    }

    function _signed(CheckpointStore.Checkpoint memory c) internal view returns (FaultProof.Artefact memory) {
        return _signedBy(c, _keyOf(c.epoch));
    }

    function _signedBy(CheckpointStore.Checkpoint memory c, uint256 key)
        internal
        view
        returns (FaultProof.Artefact memory)
    {
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(key, checkpointDigestOf(address(vault), c));
        return
            FaultProof.Artefact(FaultProof.Kind.Checkpoint, abi.encode(c), abi.encodePacked(r, s, v), UNCHECKED_PQ, 0);
    }

    function _pqOfCheckpoint(CheckpointStore.Checkpoint memory c) internal view returns (bytes memory) {
        return pqSignOf(c.epoch, checkpointDigestOf(address(vault), c));
    }

    function _posted(uint64 seq) internal pure returns (FaultProof.Artefact memory) {
        return FaultProof.Artefact(FaultProof.Kind.Posted, abi.encode(seq), "", "", 0);
    }

    /// @dev The next head, at `seq` with `link`, binding alice's assignment.
    function _headAt(uint64 seq, bytes32 link) internal view returns (LogHeads.HeadV2 memory head) {
        head = _nextHead();
        (head.seq, head.link) = (seq, link);
    }

    function _v2(LogHeads.HeadV2 memory head) internal view returns (FaultProof.Artefact memory) {
        uint64 epoch = vault.signerEpoch();
        (uint8 v, bytes32 r, bytes32 s) =
            vm.sign(_keyOf(epoch), hybridHeadDigest(_digestAt(head, epoch), keccak256(UNCHECKED_PQ)));
        return FaultProof.Artefact(
            FaultProof.Kind.HeadV2, abi.encode(epoch, head), abi.encodePacked(r, s, v), UNCHECKED_PQ, 0
        );
    }

    function _v1(uint64 epoch, uint64 seq, bytes32 link) internal view returns (FaultProof.Artefact memory) {
        bytes32 digest = keccak256(
            abi.encodePacked(
                "engine.log-head.v1", uint64(block.chainid), address(vault), epoch, seq, link, uint64(0), bytes32(0)
            )
        );
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(_keyOf(epoch), hybridHeadDigest(digest, keccak256(UNCHECKED_PQ)));
        return FaultProof.Artefact(
            FaultProof.Kind.HeadV1,
            abi.encode(epoch, seq, link, uint64(0), bytes32(0)),
            abi.encodePacked(r, s, v),
            UNCHECKED_PQ,
            0
        );
    }

    function _seal(uint64 seq, uint64 epoch, bytes32 link) internal view returns (FaultProof.Artefact memory) {
        return _sealBy(seq, epoch, link, _keyOf(epoch == 0 ? 1 : epoch));
    }

    function _sealBy(uint64 seq, uint64 epoch, bytes32 link, uint256 key)
        internal
        view
        returns (FaultProof.Artefact memory)
    {
        bytes32 digest = keccak256(
            abi.encodePacked("engine.command-origin.seal.v2", uint64(block.chainid), address(vault), seq, epoch, link)
        );
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(key, digest);
        return FaultProof.Artefact(FaultProof.Kind.Seal, abi.encode(seq, epoch, link), abi.encodePacked(r, s, v), "", 0);
    }

    /// @dev The private key of signer epoch `epoch`'s signer, or of the one in force for an epoch not begun.
    function _keyOf(uint64 epoch) internal view returns (uint256) {
        address signer = vault.signerAtEpoch(epoch);
        return privateKeyOf[signer == address(0) ? vault.signerAtEpoch(vault.signerEpoch()) : signer];
    }

    function pqSignOf(uint64 epoch, bytes32 digest) internal view returns (bytes memory) {
        return pqSign(vault.signerPqAtEpoch(epoch), digest);
    }
}
