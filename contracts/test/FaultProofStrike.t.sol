// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {StdStorage, stdStorage} from "forge-std/Test.sol";

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {FaultProof} from "../src/FaultProof.sol";
import {LogHeads, hybridHeadDigest} from "../src/LogHeads.sol";
import {OperatorRegistry} from "../src/OperatorRegistry.sol";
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
    using stdStorage for StdStorage;

    address internal prover = makeAddr("prover");
    address internal payee = makeAddr("payee");
    address internal copier = makeAddr("copier");
    CheckpointStore internal store;
    StdStorage internal slots;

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

    /// @notice A posted checkpoint proves in its signed form, as its posting transaction carries it, and stays the same
    /// evidence once a strike refused it and another checkpoint was posted at its seq.
    function test_aPostedCheckpointProvesInItsSignedFormWhateverTheVaultHoldsSince() public {
        // A liveness promotion first, so the members' keys rest on an epoch the strike leaves and it promotes.
        _lapse();
        schedule.promote();
        _beat();
        CheckpointStore.Checkpoint memory posted = _post(40, "posted");
        CheckpointStore.Checkpoint memory other = _checkpoint(40, "another history");
        (FaultProof.Artefact memory held, FaultProof.Artefact memory signed) = (_signed(posted), _signed(other));
        address signer = vault.signerAtEpoch(2);
        vm.expectEmit(address(store));
        emit CheckpointStore.CheckpointsStruck(2, address(faultProof), signer, 40, 1, false, 0, signer);
        faultProof.strike(held, signed, address(0));
        assertFalse(store.hasCheckpointAt(40), "the posted checkpoint is struck");
        assertEq(vault.signerEpoch(), 3, "promoted in the strike");
        // The next epoch posts again at seq 40; the struck checkpoint's signed form proves as before.
        _beat();
        _post(40, "the next epoch's 40");
        assertEq(store.checkpointEpochAt(40), 3);
        (uint64 epoch,,) = faultProof.strike(held, signed, address(0));
        assertEq(epoch, 2);
        assertEq(faultProof.strikes(2), 2);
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
        // An assignment that never held office names no one, so the proof names alice's, and strikes all the same.
        (b.turn, b.position) = (turn + 7, 3);
        (, address member,) = faultProof.strike(_v2(a), _v2(b), address(0));
        assertEq(member, alice);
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

    function test_theFirstCommittedProofSlashesTheMembersWholeBondForItsRecipient() public {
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
        assertEq(staking.lockedBond(alice), 0, "the whole bond");
        assertFalse(registry.isEligible(alice), "slashed below the minimum, she stops qualifying");
        assertEq(monkey.balanceOf(address(faultProof)), bond, "held as the epoch's reward");
        assertEq(monkey.balanceOf(payee), 0);
        assertEq(faultProof.strikes(1), 1);
        // The reward pays once the challenge window has passed since the first claim, to anyone's call, once.
        (address recipient,,, uint64 settlesAt,,) = faultProof.rewards(1);
        assertEq(recipient, payee);
        assertEq(settlesAt, block.timestamp + store.challengeWindow());
        vm.expectRevert(abi.encodeWithSelector(FaultProof.RewardOpen.selector, uint64(1), uint256(settlesAt)));
        faultProof.settle(1);
        vm.warp(settlesAt);
        vm.expectEmit(address(faultProof));
        emit FaultProof.RewardPaid(1, payee, bond);
        vm.prank(copier);
        faultProof.settle(1);
        assertEq(monkey.balanceOf(payee), bond);
        assertTrue(faultProof.paid(1));
        vm.expectRevert(abi.encodeWithSelector(FaultProof.AlreadyPaid.selector, uint64(1)));
        faultProof.settle(1);
        vm.expectRevert(abi.encodeWithSelector(FaultProof.NoReward.selector, uint64(2)));
        faultProof.settle(2);
    }

    function test_aProofWithNoEarlierCommitmentStrikesAndClaimsNothing() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        // No commitment, then one made in the same block: neither claims.
        (,, uint256 taken) = faultProof.strike(a, b, payee);
        assertEq(taken, 0);
        faultProof.commit(faultProof.commitmentOf(a, b, payee));
        (,, taken) = faultProof.strike(a, b, payee);
        assertEq(taken, 0);
        assertEq(staking.lockedBond(alice), MIN_BOND);
        assertTrue(store.epochStruck(1), "the strike does not wait for a commitment");
        // From a later block the commitment claims.
        vm.roll(block.number + 1);
        (,, taken) = faultProof.strike(a, b, payee);
        assertEq(taken, MIN_BOND);
        assertEq(faultProof.strikes(1), 3);
        assertEq(_settle(1), payee);
    }

    /// @notice A copier who sees a committed proof, commits to it under its own recipient and lands it first, even
    /// with recipient zero, takes nothing: the earlier commitment takes the reward over, and the copier's claim
    /// afterwards changes nothing.
    function test_theEarliestCommitmentTakesTheRewardHoweverACopyLandsFirst() public {
        CheckpointStore.Checkpoint memory posted = _post(40, "forged 40");
        CheckpointStore.Checkpoint memory real = _checkpoint(40, "the real 40");
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = (_signed(posted), _signed(real));
        _commit(a, b, payee);
        // The proof shows, as a reveal that reverts would show it; the copier strikes first with no recipient, then
        // commits and claims under its own.
        vm.startPrank(copier);
        faultProof.strike(a, b, address(0));
        assertFalse(store.hasCheckpointAt(40), "struck");
        faultProof.commit(faultProof.commitmentOf(a, b, copier));
        vm.roll(block.number + 1);
        (,, uint256 taken) = faultProof.strike(a, b, copier);
        vm.stopPrank();
        assertEq(taken, MIN_BOND, "the first claim slashes");
        (address recipient,,,,,) = faultProof.rewards(1);
        assertEq(recipient, copier);
        // The prover's own proof, its posted checkpoint struck, proves as committed and takes the reward over.
        vm.prank(prover);
        (,, taken) = faultProof.strike(a, b, payee);
        assertEq(taken, 0, "slashed once");
        (recipient,,,,,) = faultProof.rewards(1);
        assertEq(recipient, payee);
        // The copier's claim again changes nothing: its commitment is the later.
        vm.prank(copier);
        faultProof.strike(a, b, copier);
        assertEq(_settle(1), payee);
        assertEq(monkey.balanceOf(payee), MIN_BOND);
        assertEq(monkey.balanceOf(copier), 0);
    }

    /// @notice An earlier commitment arriving once the reward's time has come takes nothing: the reward is fixed then.
    function test_noClaimTakesTheRewardOverOnceItsTimeHasCome() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        faultProof.commit(faultProof.commitmentOf(a, b, payee));
        vm.roll(block.number + 1);
        _commit(a, b, copier);
        faultProof.strike(a, b, copier);
        (,,, uint64 settlesAt,,) = faultProof.rewards(1);
        vm.warp(settlesAt - 1);
        uint256 snapshot = vm.snapshotState();
        faultProof.strike(a, b, payee);
        (address before,,,,,) = faultProof.rewards(1);
        assertEq(before, payee, "the earlier commitment takes it over until its time");
        vm.revertToState(snapshot);
        vm.warp(settlesAt);
        faultProof.strike(a, b, payee);
        assertEq(_settle(1), copier);
    }

    function test_aLaterProofNamingTheSameMemberClaimsOnlyAnEarlierCommitment() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        CheckpointStore.Checkpoint memory c = _checkpoint(50, "root 50");
        CheckpointStore.Checkpoint memory d = _checkpoint(50, "another root 50");
        (FaultProof.Artefact memory x, FaultProof.Artefact memory y) = (_signed(c), _signed(d));
        // The second proof's commitment is the earlier; the first proof's claim is the first.
        faultProof.commit(faultProof.commitmentOf(x, y, copier));
        vm.roll(block.number + 1);
        _commit(a, b, payee);
        (,, uint256 taken) = faultProof.strike(a, b, payee);
        assertEq(taken, MIN_BOND);
        (,, taken) = faultProof.strike(x, y, copier);
        assertEq(taken, 0);
        assertEq(faultProof.strikes(1), 2, "recorded");
        assertEq(_settle(1), copier, "the earlier commitment");
        assertEq(monkey.balanceOf(payee), 0);
    }

    function test_aConflictWithASealStrikesAndPausesAndPaysNothing() public {
        CheckpointStore.Checkpoint memory c = _checkpoint(40, "root");
        FaultProof.Artefact memory a = _signed(c);
        FaultProof.Artefact memory b = _seal(40, 1, keccak256("another seal link"));
        _commit(a, b, payee);
        (, address member, uint256 taken) = faultProof.strike(a, b, payee);
        assertEq(member, address(0));
        assertEq(taken, 0);
        (address recipient,,,,,) = faultProof.rewards(1);
        assertEq(recipient, address(0));
        assertEq(staking.lockedBond(alice), MIN_BOND, "no slash");
        assertTrue(store.strikePaused());
        assertEq(vault.checkpointSigner(), address(0));
    }

    function test_aConflictNamingNoSingleMemberWhoHeldOfficePaysNothing() public {
        // Two assignments of different members that each held office under the epoch: alice's turn, then bob's, whom
        // the next turn draws and the keys pass to in the same epoch.
        _deployLiveness();
        store = vault.checkpointStore();
        address[] memory order = new address[](1);
        order[0] = alice;
        _startTurn(order, bob);
        _beat();
        CheckpointStore.Checkpoint memory b = _checkpoint(40, "another root");
        _draw(turn + 1);
        vm.warp(schedule.boundary(turn + 1));
        _beat();
        CheckpointStore.Checkpoint memory a = _checkpoint(40, "root");
        assertEq(a.turn, turn + 1);
        assertTrue(logHeads.boundUnder(a.turn, a.position, 1) && logHeads.boundUnder(b.turn, b.position, 1));
        _expectUnpaid(_signed(a), _signed(b));
        // Two assignments that never held office under the epoch.
        setUp();
        (a, b) = (_checkpoint(40, "root"), _checkpoint(40, "another root"));
        (a.turn, b.turn) = (turn + 7, turn + 7);
        _expectUnpaid(_signed(a), _signed(b));
        // Two v1 heads name no assignment at all.
        setUp();
        _expectUnpaid(_v1(1, 40, keccak256("one")), _v1(1, 40, keccak256("two")));
    }

    /// @notice An artefact names the member of the assignment at the turn and position it signs, whatever release and
    /// generation it writes, and an assignment that held no office names no one, as turn zero does: whoever signs a
    /// forged artefact cannot void the slash with junk there, and nothing unsigned steers it.
    function test_anArtefactNamesTheMemberAtTheTurnAndPositionItSigns() public {
        CheckpointStore.Checkpoint memory a = _checkpoint(40, "root");
        CheckpointStore.Checkpoint[3] memory forged;
        for (uint256 i; i < 3; ++i) {
            forged[i] = _checkpoint(40, "forged root");
        }
        forged[0].release = keccak256("junk release");
        forged[1].generation = 99;
        (forged[2].turn, forged[2].position) = (turn + 7, 3);
        for (uint256 i; i < 3; ++i) {
            if (i > 0) setUp();
            FaultProof.Artefact memory junk = _signed(forged[i]);
            _commit(_signed(a), junk, payee);
            (, address member, uint256 taken) = faultProof.strike(_signed(a), junk, payee);
            assertEq(member, alice);
            assertEq(taken, MIN_BOND);
        }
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
        _commit(_signed(a), moved, payee);
        (, address member, uint256 taken) = faultProof.strike(_signed(a), moved, payee);
        assertEq(member, alice);
        assertEq(taken, MIN_BOND);
    }

    function test_aMemberWithNoBondLeftPaysNothing() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        // A dispute already took her bond.
        vm.prank(address(faultProof));
        staking.slashBond(alice, type(uint256).max, copier);
        _commit(a, b, payee);
        (, address member, uint256 taken) = faultProof.strike(a, b, payee);
        assertEq(member, alice);
        assertEq(taken, 0);
        assertEq(_settle(1), payee);
        assertEq(monkey.balanceOf(payee), 0, "a key with no self-bond pays nothing");
    }

    function test_aSlashTheStakingContractRefusesLeavesTheRewardToALaterProof() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        _commit(a, b, payee);
        vm.mockCallRevert(address(staking), abi.encodeWithSelector(Staking.slashBond.selector), "refused");
        (,, uint256 taken) = faultProof.strike(a, b, payee);
        assertEq(taken, 0);
        (address recipient,,,,,) = faultProof.rewards(1);
        assertEq(recipient, address(0));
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
        CheckpointStore.Checkpoint memory forged = _post(40, "forged 40");
        CheckpointStore.Checkpoint memory other = _checkpoint(40, "the real 40");
        vm.recordLogs();
        faultProof.strike(_signed(forged), _signed(other), address(0));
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

    /// @notice A strike of an earlier epoch whose young checkpoint the epoch in force went on from retires the signer
    /// in force too and promotes at once, past the key holder of the epoch in force, at the latest checkpoint left.
    function test_aStrikeOfAnEarlierEpochTheEpochInForceWentOnFromPromotesAtOnce() public {
        _post(30, "past 30");
        vm.warp(block.timestamp + 1 hours);
        _lapse();
        schedule.promote();
        _beat();
        CheckpointStore.Checkpoint memory posted40 = _post(40, "epoch 2's young 40");
        CheckpointStore.Checkpoint memory young = abi.decode(abi.encode(posted40), (CheckpointStore.Checkpoint));
        // A liveness promotion before any proof: epoch 3 goes on from epoch 2's checkpoint at 40.
        _lapse();
        schedule.promote();
        assertEq(vault.signerEpoch(), 3);
        address holder = schedule.turnOf(turn).candidate;
        _beat();
        young.root = keccak256("another 40");
        faultProof.strike(_signed(posted40), _signed(young), address(0));
        assertTrue(store.epochStruck(2) && store.epochStruck(3), "the struck epoch and the epoch in force");
        assertEq(vault.struckEpoch(), 3);
        assertEq(vault.signerEpoch(), 4, "promoted in the strike");
        assertTrue(vault.checkpointSigner() != address(0));
        assertTrue(schedule.turnOf(turn).candidate != holder, "past the key holder of the epoch in force");
        (OperatorSchedule.Assignment memory promoted,,) =
            schedule.assignmentHeadOf(turn, schedule.turnOf(turn).position);
        assertEq(promoted.signerEpoch, 4);
        assertEq(promoted.headSeq, 0, "no head of the retired epoch");
        assertEq(promoted.checkpointSeq, 30, "the latest checkpoint left");
        assertTrue(store.strikePaused());
    }

    /// @notice A strike after the guardian has retired the signer promotes no one: the guardian's halt holds until the
    /// timelock installs the next signer.
    function test_aStrikeAfterTheGuardiansRetirementPromotesNoOne() public {
        _lapse();
        schedule.promote();
        _beat();
        vm.prank(multisig);
        vault.retireSigner();
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) = _hybridConflict();
        faultProof.strike(a, b, address(0));
        assertEq(vault.signerEpoch(), 2, "no promotion");
        assertEq(vault.checkpointSigner(), address(0));
        assertTrue(store.epochStruck(2));
        vm.expectRevert();
        schedule.promote();
    }

    /// @notice A struck epoch's heads count for no one: its fresh head no longer names the key holder, which the walk
    /// names from where the epoch found the keys, the promoted member, and a promotion out of it fixes none of them.
    function test_aStruckEpochsHeadsNameNoKeyHolderAndFixNoPromotion() public {
        _lapse();
        schedule.promote();
        address promoted = schedule.turnOf(turn).candidate;
        LogHeads.HeadV2 memory head = _beat();
        assertTrue(logHeads.freshRelease() != 0);
        _registerStandby(alice);
        CheckpointStore.Checkpoint memory c = _checkpoint(head.seq, "root");
        c.prefix = keccak256("another prefix");
        vm.mockCallRevert(address(schedule), abi.encodeWithSelector(OperatorSchedule.promote.selector), "held");
        faultProof.strike(_signed(c), _v2(head), address(0));
        assertEq(logHeads.freshRelease(), bytes32(0), "no head of the struck epoch is fresh");
        (address holder, uint64 epoch, bool struck) = logHeads.promotionHolder();
        assertEq(holder, promoted, "where the epoch found the keys");
        assertEq(epoch, 2);
        assertTrue(struck);
        (uint64 headSeq, bytes32 headLink, uint64 checkpointSeq,) = logHeads.promotionAnchors(2);
        assertEq(headSeq, 0);
        assertEq(headLink, bytes32(0));
        assertEq(checkpointSeq, store.latestSeq());
    }

    /// @notice A latch a struck epoch's head made names no key holder: the walk passes over it to where the epoch found
    /// the keys, so a head the stolen key posted for another member's turn cannot steer which member a promotion skips.
    function test_aStruckEpochsLatchNamesNoKeyHolder() public {
        _deployLiveness();
        store = vault.checkpointStore();
        address[] memory order = new address[](1);
        order[0] = alice;
        _startTurn(order, bob);
        _beat();
        _draw(turn + 1);
        vm.warp(schedule.boundary(turn + 1));
        LogHeads.HeadV2 memory head = _beat();
        (address before,) = logHeads.keyHolder();
        assertEq(before, bob, "bob's fresh head names him");
        CheckpointStore.Checkpoint memory c = _checkpoint(head.seq, "root");
        c.prefix = keccak256("another prefix");
        vm.mockCallRevert(address(schedule), abi.encodeWithSelector(OperatorSchedule.promote.selector), "held");
        faultProof.strike(_signed(c), _v2(head), address(0));
        (address holder,) = logHeads.keyHolder();
        assertTrue(holder != bob && holder != alice, "no struck latch names a holder");
    }

    /// @notice After a strike, the promotion names neither the member the walk finds holding the key nor any member that
    /// held an assignment of the turn, which may have taken the struck key by handover. Epoch 2 begins with a promotion
    /// in alice's turn, and the next turn's member, carol, takes its key at her boundary; a strike of epoch 2 passes over
    /// her struck latch to the promoted member, so carol, who holds a key vouched for under epoch 1, is never promoted.
    function test_aStrikesPromotionPassesOverEveryMemberAssignedInTheTurn() public {
        _deployLiveness();
        store = vault.checkpointStore();
        address[] memory order = new address[](1);
        order[0] = alice;
        _startTurn(order, carol);
        _beat();
        _lapse();
        schedule.promote();
        assertEq(vault.signerEpoch(), 2);
        address promoted = schedule.turnOf(turn).candidate;
        assertTrue(promoted != carol, "the fixture's promotion names another member");
        _beat();
        _draw(turn + 1);
        vm.warp(schedule.boundary(turn + 1));
        LogHeads.HeadV2 memory head = _beat();
        assertEq(head.turn, turn + 1);
        // Every member's standby key but carol's is now vouched for by epoch 2's key, which the strike excludes.
        address[4] memory members = [alice, bob, carol, dave];
        for (uint256 i; i < 4; ++i) {
            if (members[i] != carol && members[i] != promoted) _registerStandby(members[i]);
        }
        assertTrue(schedule.promotable(carol) != address(0), "carol's key, vouched under epoch 1, stays promotable");
        CheckpointStore.Checkpoint memory c = _checkpoint(head.seq, "root");
        c.prefix = keccak256("another prefix");
        faultProof.strike(_signed(c), _v2(head), address(0));
        assertEq(vault.signerEpoch(), 2, "no member that held an assignment of the turn is promoted");
        assertEq(vault.checkpointSigner(), address(0));
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.NoQualifiedPosition.selector, turn + 1));
        schedule.promote();
    }

    /// @notice A struck epoch's key holder reads at a cost that does not grow with the turns the epoch ran: its latches
    /// name no one, so the walk starts at the turn the epoch began in, and names the same member as before.
    function test_aStruckEpochsKeyHolderReadsAtACostThatDoesNotGrowWithItsTurns() public {
        uint256[2] memory runs = [uint256(1), 25];
        uint256[2] memory costs;
        address[2] memory holders;
        for (uint256 k; k < 2; ++k) {
            setUp();
            for (uint256 i; i < runs[k]; ++i) {
                _runTurn();
            }
            LogHeads.HeadV2 memory head = _beat();
            CheckpointStore.Checkpoint memory c = _checkpoint(head.seq, "root");
            c.prefix = keccak256("another prefix");
            faultProof.strike(_signed(c), _v2(head), address(0));
            assertEq(vault.signerEpoch(), 1, "epoch 1 vouched for every key, so the struck epoch stays in force");
            _coolStrike();
            bool struck;
            (holders[k],, struck) = logHeads.promotionHolder();
            costs[k] = vm.lastCallGas().gasTotalUsed;
            assertTrue(struck);
        }
        assertEq(holders[1], holders[0], "the member the epoch began with");
        assertEq(costs[1], costs[0], "the read does not grow with the turns");
    }

    /// @notice A struck epoch that a promotion began in a later turn names the member the promotion named, however many
    /// turns it ran before and after: the walk starts at the turn the epoch began in.
    function test_aStruckEpochThatAPromotionBeganNamesThePromotedMember() public {
        for (uint256 i; i < 3; ++i) {
            _runTurn();
        }
        _lapse();
        schedule.promote();
        address promoted = schedule.turnOf(turn).candidate;
        _beat();
        for (uint256 i; i < 3; ++i) {
            _runTurn();
        }
        _strikeWithEveryKeyExcluded(promoted);
        (address holder,, bool struck) = logHeads.promotionHolder();
        assertTrue(struck);
        assertEq(holder, promoted);
    }

    /// @notice A struck epoch that began in a turn nobody drew, while the turn before stood, names the member the
    /// promotion named in that turn.
    function test_aStruckEpochThatBeganInATurnNobodyDrewNamesThePromotedMember() public {
        _relay(turn + 2, keccak256(abi.encode("a later turn's seed", turn + 2)));
        vm.warp(schedule.boundary(turn + 1) + 600);
        _lapse();
        schedule.promote();
        assertEq(schedule.turnOf(turn + 1).candidate, address(0), "turn + 1 was never drawn");
        address promoted = schedule.turnOf(turn).candidate;
        _beat();
        _draw(turn + 2);
        vm.warp(schedule.boundary(turn + 2));
        turn += 2;
        _beat();
        _strikeWithEveryKeyExcluded(promoted);
        (address holder,, bool struck) = logHeads.promotionHolder();
        assertTrue(struck);
        assertEq(holder, promoted);
    }

    /// @notice While the epoch in force is struck, its promotion reads as due at once: a strike whose promotion found no
    /// promotable standby key promotes as soon as one is registered, with no heartbeat deadline to wait out.
    function test_aStruckEpochsPromotionIsDueAtOnceWhenAKeyQualifies() public {
        _lapse();
        schedule.promote();
        assertEq(vault.signerEpoch(), 2);
        address promoted = schedule.turnOf(turn).candidate;
        LogHeads.HeadV2 memory head = _beat();
        // The members that held no assignment of the turn take keys epoch 2's key vouches for, which the strike excludes.
        address[4] memory members = [alice, bob, carol, dave];
        address waiting;
        for (uint256 i; i < 4; ++i) {
            if (members[i] == alice || members[i] == promoted) continue;
            _registerStandby(members[i]);
            waiting = members[i];
        }
        assertGt(schedule.promotionDueAt(), block.timestamp, "a heartbeat holds the ordinary promotion off");
        CheckpointStore.Checkpoint memory c = _checkpoint(head.seq, "root");
        c.prefix = keccak256("another prefix");
        faultProof.strike(_signed(c), _v2(head), address(0));
        assertEq(vault.signerEpoch(), 2, "no key qualified");
        assertEq(schedule.promotionDueAt(), block.timestamp, "due at once while the epoch in force is struck");
        // Alice's key, vouched under epoch 1, vouches for a new key, which inherits epoch 1 and qualifies.
        _registerStandby(waiting, _freshStandbyKey(), privateKeyOf[schedule.promotable(alice)]);
        schedule.promote();
        assertEq(vault.signerEpoch(), 3);
        assertEq(schedule.turnOf(turn).candidate, waiting);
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

    /// @notice A strike's promotion completes within its reserve at the member limit, every member registered with the
    /// longest hostname and endpoint the registry takes and the one qualifying standby key the last the scan reaches,
    /// every key before it refused at the dearest check, as a key the vault once installed: given the least gas that
    /// passes the reserve check, the strike promotes that member.
    function test_aStrikesPromotionAtTheMemberLimitCompletesWithinItsReserve() public {
        _deployLiveness();
        store = vault.checkpointStore();
        OperatorRegistry.Parameters memory wide = _parameters();
        wide.maxCandidates = uint16(registry.CANDIDATE_LIMIT());
        wide.eligibilityBps = 0;
        _govern(address(registry), abi.encodeCall(OperatorRegistry.setParameters, (wide)));
        for (uint256 i = 0; i < registry.CANDIDATE_LIMIT(); ++i) {
            _longestCandidate(makeAddr(string(abi.encode("member", i))), MIN_BOND + i * 1e18, i + 1);
        }
        // The named operator takes the one place beyond the cap.
        _longestCandidate(deployerKey, MIN_BOND, 0);
        _setRotation(true);
        _closeNext();
        setId = schedule.pendingSetId();
        (, uint64 effectiveAt, address[] memory members,) = schedule.setOf(setId);
        assertEq(members.length, registry.CANDIDATE_LIMIT() + 1);
        vm.warp(effectiveAt);
        turn = _nextTurn() + 1;
        seed = keccak256("the member limit's seed");
        _relay(turn, seed);
        _draw(turn);
        vm.warp(schedule.boundary(turn));
        _beat();
        // A liveness promotion first, so the members' keys rest on an epoch the strike leaves.
        _lapse();
        schedule.promote();
        assertEq(vault.signerEpoch(), 2);
        LogHeads.HeadV2 memory head = _beat();
        // Every key but the last member's the scan reaches reads as one the vault once installed, which it refuses
        // after every other check, so the scan reads every member in full before it finds the one it promotes.
        address late = _lastReached(members.length);
        for (uint256 i = 0; i < members.length; ++i) {
            if (members[i] == late || schedule.heldTurn(turn, members[i])) continue;
            (address key,,,,) = schedule.standbyOf(members[i]);
            slots.target(address(vault)).sig("wasSigner(address)").with_key(key).checked_write(true);
            assertEq(schedule.promotable(members[i]), address(0));
        }
        CheckpointStore.Checkpoint memory c = _checkpoint(head.seq, "root");
        c.prefix = keccak256("another prefix");
        bytes memory strike = abi.encodeCall(FaultProof.strike, (_signed(c), _v2(head), address(0)));

        uint256 snapshot = vm.snapshotState();
        (uint256 low, uint256 high) = (faultProof.PROMOTION_GAS(), 30_000_000);
        while (low < high) {
            uint256 mid = (low + high) / 2;
            _coolStrike();
            (bool ok, bytes memory reason) = address(faultProof).call{gas: mid}(strike);
            bool short = !ok && bytes4(reason) == FaultProof.PromotionGasShort.selector;
            assertTrue(ok || short, "the strike fails only on its reserve");
            vm.revertToState(snapshot);
            if (short) low = mid + 1;
            else high = mid;
        }
        _coolStrike();
        (bool landed,) = address(faultProof).call{gas: low}(strike);
        assertTrue(landed);
        emit log_named_uint("the least gas a pausing strike lands with at the member limit", low);
        assertEq(vault.signerEpoch(), 3, "the promotion completed within the reserve");
        assertEq(schedule.turnOf(turn).candidate, late);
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
        (address recipient,,,,,) = faultProof.rewards(1);
        assertEq(recipient, address(0));
        assertEq(staking.lockedBond(alice), MIN_BOND);
    }

    /// @dev Pays epoch `epoch`'s reward once its time has come, returning its recipient.
    function _settle(uint64 epoch) internal returns (address recipient) {
        (,,, uint64 settlesAt,,) = faultProof.rewards(epoch);
        vm.warp(settlesAt);
        (recipient,) = faultProof.settle(epoch);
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
        return FaultProof.Artefact(FaultProof.Kind.Checkpoint, abi.encode(c), abi.encodePacked(r, s, v), UNCHECKED_PQ);
    }

    function _pqOfCheckpoint(CheckpointStore.Checkpoint memory c) internal view returns (bytes memory) {
        return pqSignOf(c.epoch, checkpointDigestOf(address(vault), c));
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
        return
            FaultProof.Artefact(
                FaultProof.Kind.HeadV2, abi.encode(epoch, head), abi.encodePacked(r, s, v), UNCHECKED_PQ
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
            UNCHECKED_PQ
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
        return FaultProof.Artefact(FaultProof.Kind.Seal, abi.encode(seq, epoch, link), abi.encodePacked(r, s, v), "");
    }

    /// @dev Draws the next turn, relays the seed of the one after it, and moves into the next turn, whose first head
    /// latches it.
    function _runTurn() internal {
        _draw(turn + 1);
        _relay(turn + 2, keccak256(abi.encode("a later turn's seed", turn + 2)));
        vm.warp(schedule.boundary(turn + 1));
        turn += 1;
        _beat();
    }

    /// @dev Has the signer epoch in force vouch for a new standby key of every member but `promoted`, whose key a
    /// promotion consumed, and strikes that epoch, whose promotion then finds no key it may install.
    function _strikeWithEveryKeyExcluded(address promoted) internal {
        address[4] memory members = [alice, bob, carol, dave];
        for (uint256 i; i < 4; ++i) {
            if (members[i] != promoted) _registerStandby(members[i]);
        }
        uint64 epoch = vault.signerEpoch();
        LogHeads.HeadV2 memory head = _beat();
        CheckpointStore.Checkpoint memory c = _checkpoint(head.seq, "root");
        c.prefix = keccak256("another prefix");
        faultProof.strike(_signed(c), _v2(head), address(0));
        assertEq(vault.signerEpoch(), epoch, "no key qualified, so the struck epoch stays in force");
    }

    /// @dev Registers `candidate` as `_candidate` does, with the longest hostname and handover endpoint the registry
    /// takes, delegating its own stake to itself.
    function _longestCandidate(address candidate, uint256 stake, uint256 seed) internal {
        _stake(candidate, stake);
        bytes memory authorization = _authorization(candidate);
        bytes memory pqAuthorization = _pqAuthorization(candidate);
        OperatorRegistry.Registration memory registration = _registration(_key(candidate), MIN_BOND, seed);
        registration.apiHostname = string(_filled(253, "a"));
        registration.handoverEndpoint = string(_filled(512, "h"));
        vm.prank(candidate);
        registry.register(registration, authorization, pqAuthorization);
        _govern(
            address(registry),
            abi.encodeCall(OperatorRegistry.setReleaseApproval, (candidate, _digest(seed), CONFIG, true))
        );
        _registerStandby(candidate);
        _delegate(candidate, candidate);
    }

    function _filled(uint256 length, bytes1 fill) internal pure returns (bytes memory filled) {
        filled = new bytes(length);
        for (uint256 i = 0; i < length; ++i) {
            filled[i] = fill;
        }
    }

    /// @dev Of the members a struck promotion in `turn` may name, those that held no assignment of it, the one its scan
    /// reaches last: the positions after the current one through one whole scan of a set of `count` members past the
    /// later of the weighted positions and the current one.
    function _lastReached(uint256 count) internal view returns (address late) {
        uint16 current = schedule.turnOf(turn).position;
        uint16 weighted = schedule.MAX_DRAW_POSITIONS();
        uint256 last = (current < weighted ? weighted - 1 : current) + count;
        address[] memory reached = new address[](count);
        uint256 found;
        for (uint256 position = current + 1; position <= last; ++position) {
            address member = schedule.memberAt(setId, seed, turn, uint16(position));
            if (schedule.heldTurn(turn, member)) continue;
            bool seen;
            for (uint256 i = 0; i < found && !seen; ++i) {
                seen = reached[i] == member;
            }
            if (!seen) (reached[found++], late) = (member, member);
        }
    }

    /// @dev Cools every contract a strike and its promotion read, as a strike's own transaction finds them.
    function _coolStrike() internal {
        vm.cool(address(faultProof));
        vm.cool(address(vault));
        vm.cool(address(store));
        vm.cool(address(schedule));
        vm.cool(address(registry));
        vm.cool(address(logHeads));
        vm.cool(address(staking));
        vm.cool(address(vault.pqVerifier()));
        vm.cool(address(ARB));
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
