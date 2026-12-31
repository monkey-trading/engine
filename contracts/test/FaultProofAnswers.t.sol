// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {FaultProof} from "../src/FaultProof.sol";
import {LogHeads} from "../src/LogHeads.sol";
import {StrikeTest} from "./helpers/StrikeTest.sol";
import {pqSign} from "./mocks/MockPqVerifier.sol";

/// `FaultProof.strike` with the trading server's v2 signed answers (`Kind.Answer`) and stream frames (`Kind.Frame`),
/// which name the signer epoch, turn assignment, seq and command prefix of the history they come from. An answer or
/// frame conflicts with a checkpoint, a head, another answer or a frame of its epoch that names another prefix at its
/// seq, and with nothing else; its ECDSA half signs its digest itself, which binds every field and its tag, and its
/// ML-DSA-65 half, which a frame between chain points lacks, is verified when present. Artefacts that carry both halves
/// and identify a member slash its self-bond. The fault proof holds half of the bond for the member's appeal and pays
/// the rest to a committed recipient. A frame with ECDSA alone strikes and pauses and pays nothing.
contract FaultProofAnswersTest is StrikeTest {
    bytes internal constant ANSWER_TAG = "engine.response.v2";
    bytes internal constant FRAME_TAG = "engine.frame.v2";

    /// @dev What an answer or frame names, in the order `FaultProof.Artefact` encodes it.
    struct Named {
        uint64 epoch;
        uint64 turn;
        uint16 position;
        uint64 seq;
        bytes32 prefix;
        bytes32 inner;
    }

    // ── What conflicts ──

    function test_anAnswerConflictsWithACheckpointAHeadAnAnswerOrAFrameNamingAnotherPrefix() public {
        FaultProof.Kind[5] memory kinds = [
            FaultProof.Kind.Checkpoint,
            FaultProof.Kind.HeadV2,
            FaultProof.Kind.HeadV1,
            FaultProof.Kind.Answer,
            FaultProof.Kind.Frame
        ];
        for (uint256 i; i < kinds.length; ++i) {
            if (i > 0) setUp();
            CheckpointStore.Checkpoint memory c = _checkpoint(40, "root");
            FaultProof.Artefact memory answer = _answer(40, keccak256("another prefix"));
            FaultProof.Artefact[5] memory others = [
                _signed(c),
                _v2(_headAt(40, c.prefix)),
                _v1(1, 40, c.prefix),
                _answer(40, c.prefix),
                _point(40, c.prefix)
            ];
            vm.expectEmit(address(faultProof));
            emit FaultProof.EquivocationProven(
                1, 40, address(this), FaultProof.Kind.Answer, kinds[i], true, alice, address(0), 0
            );
            (uint64 epoch, address member,) = faultProof.strike(answer, others[i], address(0));
            assertEq(epoch, 1);
            assertEq(member, alice, "the answer names her assignment");
            assertTrue(store.epochStruck(1));
        }
    }

    function test_agreeingOrUnrelatedArtefactsOrASealProveNothing() public {
        CheckpointStore.Checkpoint memory c = _checkpoint(40, "root");
        bytes32 prefix = c.prefix;
        FaultProof.Artefact memory answer = _answer(40, prefix);
        Named memory otherInner = _named(40, prefix);
        otherInner.inner = keccak256("another answer of the same history");
        // The same prefix in a checkpoint, a head, another answer and a frame; another seq; a seal at the seq.
        FaultProof.Artefact[7] memory others = [
            _signed(c),
            _v2(_headAt(40, prefix)),
            _signedAs(FaultProof.Kind.Answer, otherInner, true),
            _frame(40, prefix),
            _answer(41, keccak256("another prefix")),
            _seal(40, 1, keccak256("another seal link")),
            _seal(40, 1, prefix)
        ];
        for (uint256 i; i < others.length; ++i) {
            vm.expectRevert(FaultProof.NotConflicting.selector);
            faultProof.strike(answer, others[i], address(0));
            vm.expectRevert(FaultProof.NotConflicting.selector);
            faultProof.strike(others[i], answer, address(0));
        }
        FaultProof.Artefact memory frame = _frame(40, keccak256("another prefix"));
        vm.expectRevert(FaultProof.NotConflicting.selector);
        faultProof.strike(frame, others[5], address(0));
        // An answer of the next epoch at the same seq naming another prefix.
        _lapse();
        schedule.promote();
        FaultProof.Artefact memory later = _answer(40, keccak256("another prefix"));
        vm.expectRevert(FaultProof.NotConflicting.selector);
        faultProof.strike(answer, later, address(0));
        assertFalse(store.epochStruck(1) || store.epochStruck(2));
    }

    // ── Signatures ──

    /// @notice The ECDSA half signs the digest, which binds the tag and every field: an answer with any field changed
    /// after signing, or presented as the other kind, is refused at its ECDSA half.
    function test_aChangedFieldOrTheOtherTagFailsTheEcdsaHalf() public {
        FaultProof.Artefact memory c = _signed(_checkpoint(40, "root"));
        Named memory signed = _named(40, keccak256("another prefix"));
        FaultProof.Artefact memory answer = _signedAs(FaultProof.Kind.Answer, signed, true);
        // Epoch 2's signer reads as epoch 1's, so only the digest can refuse an answer moved to epoch 2.
        vm.mockCall(
            address(vault), abi.encodeCall(vault.signerAtEpoch, (uint64(2))), abi.encode(vault.signerAtEpoch(1))
        );
        for (uint256 field; field < 6; ++field) {
            Named memory changed = _named(40, keccak256("another prefix"));
            if (field == 0) changed.epoch = 2;
            if (field == 1) changed.turn += 1;
            if (field == 2) changed.position += 1;
            if (field == 3) changed.seq += 1;
            if (field == 4) changed.prefix = keccak256("a third prefix");
            if (field == 5) changed.inner = keccak256("another inner hash");
            answer.fields = _fields(changed);
            vm.expectRevert(FaultProof.InvalidSigner.selector);
            faultProof.strike(c, answer, address(0));
        }
        vm.clearMockedCalls();
        answer.fields = _fields(signed);
        FaultProof.Artefact memory point = _point(40, keccak256("another prefix"));
        (answer.kind, point.kind) = (FaultProof.Kind.Frame, FaultProof.Kind.Answer);
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faultProof.strike(c, answer, address(0));
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faultProof.strike(c, point, address(0));
        answer.kind = FaultProof.Kind.Answer;
        faultProof.strike(c, answer, address(0));
        assertTrue(store.epochStruck(1));
    }

    /// @notice Under a verifier that takes `pqSign`'s encoding alone, an answer or frame whose ML-DSA-65 half is
    /// altered, another artefact's, the other tag's over the same fields, or another key's is refused, though its
    /// ECDSA half, which does not bind the ML-DSA half, recovers.
    function test_anAlteredOrSwappedMlDsaHalfProvesNothing() public {
        _checkPq();
        CheckpointStore.Checkpoint memory c = _checkpoint(40, "root");
        FaultProof.Artefact memory checkpoint = _signed(c);
        checkpoint.pqSignature = _pqOfCheckpoint(c);
        Named memory n = _named(40, keccak256("another prefix"));
        FaultProof.Artefact memory answer = _signedAs(FaultProof.Kind.Answer, n, true);
        FaultProof.Artefact memory point = _signedAs(FaultProof.Kind.Frame, n, true);
        bytes memory good = answer.pqSignature;
        bytes memory altered = bytes.concat(good);
        altered[altered.length - 1] ^= 0x01;
        bytes[4] memory refused = [
            altered,
            point.pqSignature,
            checkpoint.pqSignature,
            pqSign(keccak256("another key"), _digestOf(FaultProof.Kind.Answer, n))
        ];
        for (uint256 i; i < refused.length; ++i) {
            answer.pqSignature = refused[i];
            vm.expectRevert(FaultProof.InvalidPqSignature.selector);
            faultProof.strike(checkpoint, answer, address(0));
        }
        point.pqSignature = good;
        vm.expectRevert(FaultProof.InvalidPqSignature.selector);
        faultProof.strike(checkpoint, point, address(0));
        assertFalse(store.epochStruck(1));
        answer.pqSignature = good;
        faultProof.strike(checkpoint, answer, address(0));
        assertTrue(store.epochStruck(1));
    }

    function test_answerDigestIsTheTaggedPackedFieldsForAnAnswerOrAFrameAlone() public {
        Named memory n = _named(40, keccak256("a prefix"));
        bytes memory fields = _fields(n);
        bytes32 answer = faultProof.answerDigest(FaultProof.Kind.Answer, fields);
        bytes32 frame = faultProof.answerDigest(FaultProof.Kind.Frame, fields);
        assertEq(answer, _digestOf(FaultProof.Kind.Answer, n));
        assertEq(frame, _digestOf(FaultProof.Kind.Frame, n));
        assertTrue(answer != frame);
        // The tag, then 8 + 20 + 8 + 8 + 2 + 8 + 32 + 32 bytes.
        assertEq(_preimage(FaultProof.Kind.Answer, n).length, 18 + 118);
        assertEq(_preimage(FaultProof.Kind.Frame, n).length, 15 + 118);
        for (uint8 kind; kind < 4; ++kind) {
            vm.expectRevert(abi.encodeWithSelector(FaultProof.NotAnAnswer.selector, kind));
            faultProof.answerDigest(FaultProof.Kind(kind), fields);
        }
    }

    // ── Who is paid ──

    function test_anAnswerAndAPointNamingAMemberPayTheCommittedRecipient() public {
        FaultProof.Artefact memory answer = _answer(40, keccak256("one prefix"));
        FaultProof.Artefact memory point = _point(40, keccak256("another prefix"));
        _commit(answer, point, payee);
        assertEq(uint8(FaultProof.Kind.Answer), 4);
        assertEq(uint8(FaultProof.Kind.Frame), 5);
        vm.expectEmit(address(faultProof));
        emit FaultProof.EquivocationProven(
            1, 40, prover, FaultProof.Kind.Answer, FaultProof.Kind.Frame, true, alice, payee, MIN_BOND
        );
        vm.prank(prover);
        (, address member, uint256 taken) = faultProof.strike(answer, point, payee);
        assertEq(member, alice);
        assertEq(taken, MIN_BOND);
        assertEq(staking.lockedBond(alice), 0, "the whole bond");
        assertEq(monkey.balanceOf(address(faultProof)), MIN_BOND, "the held half and the reward");
        assertEq(faultProof.holdOf(1).amount, MIN_BOND / 2, "half held");
        assertEq(_settle(1), payee);
        assertEq(monkey.balanceOf(payee), MIN_BOND / 2);
    }

    /// @notice A frame between chain points carries ECDSA alone, as does an answer whose ML-DSA-65 half was stripped:
    /// its conflict strikes the epoch and pauses the vault, verifies no half it lacks, and pays and slashes nothing.
    function test_anEcdsaOnlyFrameOrAnswerStrikesAndPausesAndPaysNothing() public {
        for (uint256 i; i < 3; ++i) {
            if (i > 0) setUp();
            _checkPq();
            CheckpointStore.Checkpoint memory c = _checkpoint(40, "root");
            FaultProof.Artefact memory checkpoint = _signed(c);
            checkpoint.pqSignature = _pqOfCheckpoint(c);
            FaultProof.Artefact memory stripped = _answer(40, keccak256("another prefix"));
            stripped.pqSignature = "";
            FaultProof.Artefact memory a = i == 2 ? stripped : _frame(40, keccak256("another prefix"));
            FaultProof.Artefact memory b = i == 1 ? _answer(40, c.prefix) : checkpoint;
            _commit(a, b, payee);
            vm.expectEmit(address(faultProof));
            emit FaultProof.EquivocationProven(1, 40, address(this), a.kind, b.kind, false, address(0), address(0), 0);
            (, address member, uint256 taken) = faultProof.strike(a, b, payee);
            assertEq(member, address(0), "with ECDSA alone the proof names no one to pay");
            assertEq(taken, 0);
            (address recipient,,,,,) = faultProof.rewards(1);
            assertEq(recipient, address(0));
            assertEq(staking.lockedBond(alice), MIN_BOND, "no slash");
            assertTrue(store.epochStruck(1));
            assertTrue(store.strikePaused());
            assertEq(vault.checkpointSigner(), address(0));
        }
    }

    // ── Helpers ──

    /// @dev What an answer or frame of the epoch in force at `seq` naming `prefix` names, under the turn in effect's
    /// current assignment, alice's, as the trading server signs it while it holds her turn.
    function _named(uint64 seq, bytes32 prefix) internal view returns (Named memory) {
        LogHeads.HeadV2 memory head = _nextHead();
        return
            Named(
                vault.signerEpoch(), head.turn, head.position, seq, prefix, keccak256(abi.encode("inner", seq, prefix))
            );
    }

    function _fields(Named memory n) internal pure returns (bytes memory) {
        return abi.encode(n.epoch, n.turn, n.position, n.seq, n.prefix, n.inner);
    }

    /// @dev What an answer's or frame's digest hashes, packed field by field as the node signs it.
    function _preimage(FaultProof.Kind kind, Named memory n) internal view returns (bytes memory) {
        return abi.encodePacked(
            kind == FaultProof.Kind.Answer ? ANSWER_TAG : FRAME_TAG,
            uint64(block.chainid),
            address(vault),
            n.epoch,
            n.turn,
            n.position,
            n.seq,
            n.prefix,
            n.inner
        );
    }

    function _digestOf(FaultProof.Kind kind, Named memory n) internal view returns (bytes32) {
        return keccak256(_preimage(kind, n));
    }

    /// @dev `n` as an artefact of `kind` signed by its epoch's pair: ECDSA over the digest itself and, when `hybrid`,
    /// ML-DSA-65 as `EncodingPqVerifier` takes it.
    function _signedAs(FaultProof.Kind kind, Named memory n, bool hybrid)
        internal
        view
        returns (FaultProof.Artefact memory)
    {
        bytes32 digest = _digestOf(kind, n);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(_keyOf(n.epoch), digest);
        bytes memory pq = hybrid ? pqSignOf(n.epoch, digest) : bytes("");
        return FaultProof.Artefact(kind, _fields(n), abi.encodePacked(r, s, v), pq);
    }

    /// @dev A signed answer, with both halves.
    function _answer(uint64 seq, bytes32 prefix) internal view returns (FaultProof.Artefact memory) {
        return _signedAs(FaultProof.Kind.Answer, _named(seq, prefix), true);
    }

    /// @dev A frame at a chain point, with both halves.
    function _point(uint64 seq, bytes32 prefix) internal view returns (FaultProof.Artefact memory) {
        return _signedAs(FaultProof.Kind.Frame, _named(seq, prefix), true);
    }

    /// @dev A frame between chain points, with ECDSA alone.
    function _frame(uint64 seq, bytes32 prefix) internal view returns (FaultProof.Artefact memory) {
        return _signedAs(FaultProof.Kind.Frame, _named(seq, prefix), false);
    }
}
