// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {LogHeads, hybridHeadDigest} from "../src/LogHeads.sol";
import {OperatorRegistry} from "../src/OperatorRegistry.sol";
import {OperatorSchedule} from "../src/OperatorSchedule.sol";
import {PqVerifier} from "../src/PqVerifier.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {MalformedPqVerifier, MockPqVerifier, pqSign, storePqVerifier} from "./mocks/MockPqVerifier.sol";

/// The ML-DSA-65 half of log heads, under a verifier stand-in that takes `pqSign`'s encoding and nothing else. Every
/// head carries the half and stores its hash; only a head that binds an epoch, latches an assignment, names another
/// release or freshens a stale one has it verified as it posts, and reverts unless it verifies. Any other head moves
/// only the heartbeat clock and the chain of heads: the release, the key holder and a promotion read the verified
/// head, which a caller moves to the newest by submitting its posted signature. The ECDSA half signs the head bound to
/// its ML-DSA half, so a relayer cannot pair a real head with another half: a forged half needs a forged ECDSA half
/// too, which the tests sign as a forger of the ECDSA key alone would. An epoch a promotion began holds the promoted
/// standby key pair and checks heads under its ML-DSA-65 key as any other epoch does.
contract LogHeadsPqTest is LivenessTest {
    bytes internal constant FORGED = "not an ML-DSA-65 signature";

    function setUp() public {
        _deployLiveness();
        _startTurn();
        _checkPq();
    }

    /// @dev `head` as a forger of the ECDSA key alone would post it: `FORGED`, and the ECDSA half bound to it.
    function _postForged(LogHeads.HeadV2 memory head) internal {
        logHeads.postV2(head, _signWith(head, _signerKey(), FORGED), FORGED);
    }

    function test_anOrdinaryHeadWithAForgedMlDsaHalfMovesOnlyTheHeartbeat() public {
        LogHeads.HeadV2 memory first = _beat();
        _assertVerified(first);
        vm.warp(block.timestamp + 30);
        LogHeads.HeadV2 memory forged = _nextHead();
        forged.link = keccak256("a history no member holds");
        bytes memory signature = _signWith(forged, _signerKey(), FORGED);
        bytes32 digest = _digestV2(forged);
        bytes memory honest = _pqSign(forged);

        vm.expectEmit(address(logHeads));
        emit LogHeads.HeadPostedV2(1, forged.seq, forged.link, turn, 0, 0, forged.signedAt, keccak256(FORGED), FORGED);
        logHeads.postV2(forged, signature, FORGED);

        LogHeads.Head memory held = _heldHead();
        assertEq(held.seq, forged.seq, "the chain of heads moves");
        assertEq(held.postedAt, block.timestamp, "the heartbeat clock moves");
        (bytes32 committed, bytes32 pqHash) = logHeads.pqCommitments(1);
        assertEq(committed, digest, "the head's digest is stored");
        assertEq(pqHash, keccak256(FORGED), "the signature's hash is stored");
        _assertVerified(first);
        assertEq(logHeads.headRelease(1), first.release, "the release stands");
        (address holder,) = logHeads.keyHolder();
        assertEq(holder, alice, "the key holder stands");

        // A caller cannot verify it: the posted half fails, and no other is the one posted.
        vm.expectRevert(LogHeads.InvalidPqSignature.selector);
        logHeads.verifyHead(1, FORGED);
        vm.expectRevert(abi.encodeWithSelector(LogHeads.PqSignatureNotPosted.selector, 1));
        logHeads.verifyHead(1, honest);
        _assertVerified(first);
    }

    /// The ECDSA half signs the head bound to its ML-DSA half, so anyone who holds a signed head, as the signed stream
    /// hands it out, cannot post it first with another half: the post reverts and records nothing, and the enclave's
    /// own post lands and verifies when submitted.
    function test_aRealHeadPostedWithAnotherHalfIsRefused() public {
        LogHeads.HeadV2 memory first = _beat();
        vm.warp(block.timestamp + 30);
        LogHeads.HeadV2 memory head = _nextHead();
        LogHeads.HeadV2 memory other = _nextHead();
        other.link = keccak256("another head's link");
        bytes memory pq = _pqSign(head);
        bytes memory signature = _signWith(head, _signerKey(), pq);
        bytes[3] memory swapped = [FORGED, bytes(""), _pqSign(other)];
        for (uint256 i = 0; i < swapped.length; ++i) {
            vm.expectRevert(LogHeads.InvalidSigner.selector);
            logHeads.postV2(head, signature, swapped[i]);
        }
        assertEq(_heldHead().seq, first.seq, "nothing recorded");
        (, bytes32 pqHash) = logHeads.pqCommitments(1);
        assertEq(pqHash, keccak256(_pqSignAt(first, 1)), "the stored hash is still the latching head's");
        logHeads.postV2(head, signature, pq);
        logHeads.verifyHead(1, pq);
        _assertVerified(head);
    }

    function test_aLatchingHeadWithABadMlDsaHalfReverts() public {
        LogHeads.HeadV2 memory head = _nextHead();
        LogHeads.HeadV2 memory other = _nextHead();
        other.link = keccak256("another head's link");
        // Junk, nothing, and a valid half over another head's digest, each with an ECDSA half a forger bound to it.
        bytes[3] memory refused = [FORGED, bytes(""), _pqSign(other)];
        for (uint256 i = 0; i < refused.length; ++i) {
            bytes memory forged = _signWith(head, _signerKey(), refused[i]);
            vm.expectRevert(LogHeads.InvalidPqSignature.selector);
            logHeads.postV2(head, forged, refused[i]);
        }
        (uint64 latchedAt,,,,) = logHeads.latches(turn, 0);
        assertEq(latchedAt, 0, "nothing latched");
        assertFalse(logHeads.boundUnder(turn, 0, 1), "nothing bound");
        assertEq(_heldHead().seq, 0, "nothing posted");

        bytes memory pq = _pqSign(head);
        bytes memory signature = _signWith(head, _signerKey(), pq);
        vm.expectEmit(address(logHeads));
        emit LogHeads.HeadVerified(1, head.seq, head.link);
        logHeads.postV2(head, signature, pq);
        (latchedAt,,,,) = logHeads.latches(turn, 0);
        assertEq(latchedAt, block.timestamp);
        assertTrue(logHeads.boundUnder(turn, 0, 1));
        _assertVerified(head);
    }

    /// Alice's next turn keeps her release and generation, so its first head changes neither: it is verified
    /// because it latches the new turn's assignment.
    function test_aHeadLatchingARepeatTurnWithTheSameReleaseIsVerified() public {
        LogHeads.HeadV2 memory first = _beat();
        assertEq(_draw(turn + 1), alice);
        vm.warp(schedule.boundary(turn + 1) + 5);
        LogHeads.HeadV2 memory head = _nextHead();
        assertEq(head.turn, turn + 1);
        assertEq(head.release, first.release, "the same release");
        bytes memory signature = _signWith(head, _signerKey(), FORGED);
        vm.expectRevert(LogHeads.InvalidPqSignature.selector);
        logHeads.postV2(head, signature, FORGED);
        (uint64 latchedAt,,,,) = logHeads.latches(turn + 1, 0);
        assertEq(latchedAt, 0);
        _post(head);
        (latchedAt,,,,) = logHeads.latches(turn + 1, 0);
        assertEq(latchedAt, block.timestamp);
        _assertVerified(head);
    }

    /// The first head of an epoch the timelock installs mid-turn binds the assignment under it, so it is verified
    /// under that epoch's PQ key, and no other.
    function test_aHeadBindingANewEpochVerifiesUnderThatEpochsKey() public {
        _beat();
        uint256 enclaveKey = uint256(keccak256("alice's next enclave"));
        address enclave = vm.addr(enclaveKey);
        privateKeyOf[enclave] = enclaveKey;
        vm.prank(alice);
        registry.setEnclave(enclave);
        bytes32 nextKey = keccak256("alice's next enclave's ML-DSA-65 key");
        vm.prank(address(governance));
        vault.setSigner(enclave, nextKey);
        assertEq(vault.signerEpoch(), 2);

        LogHeads.HeadV2 memory head = _nextHead();
        bytes memory underEpochOne = pqSign(vault.signerPqAtEpoch(1), _digestV2(head));
        bytes memory signature = _signWith(head, enclaveKey, underEpochOne);
        vm.expectRevert(LogHeads.InvalidPqSignature.selector);
        logHeads.postV2(head, signature, underEpochOne);
        assertFalse(logHeads.boundUnder(turn, 0, 2));

        bytes memory pq = pqSign(nextKey, _digestV2(head));
        logHeads.postV2(head, _signWith(head, enclaveKey, pq), pq);
        assertTrue(logHeads.boundUnder(turn, 0, 2));
        _assertVerified(head);
    }

    /// A head naming another release than the verified one changes `headRelease` and the key holder, so it is
    /// verified as it posts; a forged one that would leave the key holder unknown reverts, and a promotion
    /// passes past it.
    function test_aHeadNamingAnotherReleaseIsVerifiedAndAForgedOneBlocksNoPromotion() public {
        LogHeads.HeadV2 memory first = _beat();
        vm.warp(block.timestamp + 30);
        LogHeads.HeadV2 memory unowned = _nextHead();
        unowned.release = keccak256("a release no candidate owns");
        bytes memory signature = _signWith(unowned, _signerKey(), FORGED);
        vm.expectRevert(LogHeads.InvalidPqSignature.selector);
        logHeads.postV2(unowned, signature, FORGED);
        assertEq(logHeads.headRelease(1), first.release);
        (address holder,) = logHeads.keyHolder();
        assertEq(holder, alice);

        // Alice moves to another release: her next head binds nothing new but names it, and is verified.
        _moveRelease(alice, 200, 0);
        vm.warp(block.timestamp + 30);
        LogHeads.HeadV2 memory moved = _nextHead();
        assertTrue(moved.release != first.release);
        signature = _signWith(moved, _signerKey(), FORGED);
        vm.expectRevert(LogHeads.InvalidPqSignature.selector);
        logHeads.postV2(moved, signature, FORGED);
        _post(moved);
        assertEq(logHeads.headRelease(1), moved.release);
        _assertVerified(moved);
        (holder,) = logHeads.keyHolder();
        assertEq(holder, alice, "the release she moved to is hers");

        _lapse();
        (uint64 promotedTurn,) = schedule.promote();
        assertEq(promotedTurn, turn, "the key holder is known, so the promotion passes");
    }

    function test_verifyHeadMakesTheNewestHeadTheVerifiedOne() public {
        LogHeads.HeadV2 memory first = _beat();
        vm.warp(block.timestamp + 30);
        LogHeads.HeadV2 memory later = _beat();
        _assertVerified(first);
        bytes memory pq = _pqSign(later);
        vm.expectEmit(address(logHeads));
        emit LogHeads.HeadVerified(1, later.seq, later.link);
        logHeads.verifyHead(1, pq);
        _assertVerified(later);
        assertEq(logHeads.headRelease(1), first.release, "the same release");
        // Verifying it again changes nothing; an epoch with no head has nothing to verify.
        logHeads.verifyHead(1, pq);
        _assertVerified(later);
        vm.expectRevert(abi.encodeWithSelector(LogHeads.PqSignatureNotPosted.selector, 9));
        logHeads.verifyHead(9, pq);
    }

    /// A v1 head stores its half's hash and digest and verifies only when a caller submits it.
    function test_aV1HeadStoresItsMlDsaHashAndVerifiesWhenSubmitted() public {
        vm.warp(schedule.boundary(turn) - 1);
        bytes32 link = keccak256("v1 link");
        bytes32 digest = keccak256(
            abi.encodePacked(
                "engine.log-head.v1",
                uint64(block.chainid),
                address(vault),
                uint64(1),
                uint64(10),
                link,
                uint64(0),
                bytes32(0)
            )
        );
        bytes memory pq = pqSign(vault.checkpointSignerPq(), digest);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(_signerKey(), hybridHeadDigest(digest, keccak256(pq)));
        // Its ECDSA half binds its ML-DSA half: posted with another, the head is refused.
        vm.expectRevert(LogHeads.InvalidSigner.selector);
        logHeads.post(10, link, 0, bytes32(0), abi.encodePacked(r, s, v), FORGED);
        vm.expectEmit(address(logHeads));
        emit LogHeads.HeadPosted(1, 10, link, keccak256(pq), pq);
        logHeads.post(10, link, 0, bytes32(0), abi.encodePacked(r, s, v), pq);
        (bytes32 committed, bytes32 pqHash) = logHeads.pqCommitments(1);
        assertEq(committed, digest);
        assertEq(pqHash, keccak256(pq));
        (uint64 verifiedSeq,,,,) = logHeads.verifiedHeads(1);
        assertEq(verifiedSeq, 0, "not verified as it posts");
        logHeads.verifyHead(1, pq);
        (verifiedSeq,,,,) = logHeads.verifiedHeads(1);
        assertEq(verifiedSeq, 10);
    }

    function test_aPromotionFixesTheVerifiedHeadAndNotAForgedNewerOne() public {
        LogHeads.HeadV2 memory first = _beat();
        vm.warp(block.timestamp + 30);
        LogHeads.HeadV2 memory forged = _nextHead();
        forged.link = keccak256("a history no member holds");
        _postForged(forged);
        assertEq(_heldHead().seq, forged.seq);
        _lapse();
        (uint64 promotedTurn, uint16 position) = schedule.promote();
        (OperatorSchedule.Assignment memory promoted,) = _assignmentOf(promotedTurn, position);
        assertEq(promoted.headSeq, first.seq, "the verified head's seq");
        assertEq(promoted.headLink, first.link, "the verified head's link");
    }

    function test_aPromotionFixesTheNewestHeadOnceACallerVerifiesIt() public {
        _beat();
        vm.warp(block.timestamp + 30);
        LogHeads.HeadV2 memory later = _beat();
        logHeads.verifyHead(1, _pqSign(later));
        _lapse();
        (uint64 promotedTurn, uint16 position) = schedule.promote();
        (OperatorSchedule.Assignment memory promoted,) = _assignmentOf(promotedTurn, position);
        assertEq(promoted.headSeq, later.seq);
        assertEq(promoted.headLink, later.link);
    }

    /// An epoch a promotion began holds the promoted standby key pair: the head that binds it verifies only under that
    /// pair's ML-DSA-65 key, and an ordinary head with a forged half moves only the heartbeat, as in any epoch.
    function test_aPromotedEpochChecksHeadsUnderTheStandbyPair() public {
        _beat();
        _lapse();
        (uint64 promotedTurn, uint16 position) = schedule.promote();
        assertEq(vault.signerEpoch(), 2);
        assertEq(vault.checkpointSignerPq(), keccak256(_standbyPq(vault.checkpointSigner())));
        LogHeads.HeadV2 memory first = _nextHead();
        assertEq(first.position, position);
        bytes memory forged = _signWith(first, _signerKey(), FORGED);
        vm.expectRevert(LogHeads.InvalidPqSignature.selector);
        logHeads.postV2(first, forged, FORGED);
        bytes memory underTheOldKey = _pqSignAt(first, 1);
        bytes memory bound = _signWith(first, _signerKey(), underTheOldKey);
        vm.expectRevert(LogHeads.InvalidPqSignature.selector);
        logHeads.postV2(first, bound, underTheOldKey);
        _post(first);
        assertTrue(logHeads.boundUnder(promotedTurn, position, 2));
        _assertVerified(first);
        vm.warp(block.timestamp + 30);
        LogHeads.HeadV2 memory next = _nextHead();
        _postForged(next);
        _assertVerified(first);
        vm.expectRevert(LogHeads.InvalidPqSignature.selector);
        logHeads.verifyHead(2, FORGED);
        _assertVerified(first);
    }

    /// A held head's signing time is bound by no rule, so a forger of the ECDSA key can date one far ahead. Posted
    /// with the release the verified head names, it is ordinary, and once an installation and a later draw make that
    /// release stale, the key holder walks the turns as before: the forged date keeps nothing fresh.
    function test_aForgedHeldHeadDatedAheadKeepsNoReleaseFresh() public {
        LogHeads.HeadV2 memory first = _beat();
        ARB.setBlockNumber(ARB.arbBlockNumber() + 10);
        LogHeads.HeadV2 memory dated = _held(_nextHead(), 1, uint64(ARB.arbBlockNumber() - 1));
        dated.signedAt = uint64(schedule.boundary(turn + 30)) * 1000;
        _postForged(dated);
        assertEq(_heldHead().signedAt, dated.signedAt);
        _assertVerified(first);

        vm.warp(schedule.boundary(turn + 1));
        _setRotation(false);
        _govern(
            address(registry),
            abi.encodeCall(
                OperatorRegistry.installOperator, (deployerKey, deployerKey, _pqKeyId(deployerKey), _digest(0), CONFIG)
            )
        );
        _setRotation(true);
        uint64 later = _nextTurn() + 1;
        _relayPicking(later, setId, bob);
        assertEq(_draw(later), bob);
        vm.warp(schedule.boundary(later));
        assertEq(logHeads.freshRelease(), bytes32(0), "the verified head was signed before the turn began");
        (address holder,) = logHeads.keyHolder();
        assertEq(holder, deployerKey, "the installed operator, as the walk names it");
    }

    /// A v1 head of an epoch a promotion began, posted once an installation has ended the turns while the promoted
    /// key stays the vault's signer, verifies only under the promoted pair's ML-DSA-65 key: not as it posts, but once a
    /// caller submits its posted half. Then it is the epoch's verified head, signed at no time, so it names no fresh
    /// release.
    function test_aV1HeadOfAPromotedEpochVerifiesUnderThePromotedPair() public {
        _beat();
        _lapse();
        schedule.promote();
        assertEq(vault.checkpointSignerPq(), keccak256(_standbyPq(vault.checkpointSigner())));
        _setRotation(false);
        vm.warp(schedule.turnsRunUntil() + 1);
        (address[] memory targets, bytes[] memory payloads) = _fallbackBatch(carol, 9, false);
        bytes32 salt = _scheduleBatch(targets, payloads);
        vm.warp(block.timestamp + GOVERNANCE_DELAY);
        _executeBatch(targets, payloads, salt);
        assertEq(vault.signerEpoch(), 2, "the promoted key stays the signer");
        (uint64 heldSeq, bytes32 heldLink,,,) = logHeads.verifiedHeads(2);
        bytes32 posted = keccak256("the promoted key's v1 head");
        _postV1(5, posted, 0, bytes32(0), true);
        (uint64 seq, bytes32 link,,,) = logHeads.verifiedHeads(2);
        assertEq(seq, heldSeq, "not verified as it posts");
        assertEq(link, heldLink, "not verified as it posts");
        logHeads.verifyHead(2, pqSign(vault.checkpointSignerPq(), _v1Digest(5, posted, 0, bytes32(0))));
        uint64 signedAt;
        (seq, link, signedAt,,) = logHeads.verifiedHeads(2);
        assertEq(seq, 5);
        assertEq(link, keccak256("the promoted key's v1 head"));
        assertEq(signedAt, 0);
        assertEq(logHeads.freshRelease(), bytes32(0));
    }

    /// Only one word holding the magic value lets a latching head through: an address with no code at the vault's
    /// slot, a revert, no data, the value in four bytes, followed by more, with other bits set, a call that runs out
    /// of gas, and the refusal word each revert it.
    function test_anythingButTheMagicWordRefusesALatchingHead() public {
        address[8] memory slots = [
            makeAddr("an externally owned account"),
            address(new MalformedPqVerifier(0)),
            address(new MalformedPqVerifier(1)),
            address(new MalformedPqVerifier(2)),
            address(new MalformedPqVerifier(3)),
            address(new MalformedPqVerifier(4)),
            address(new MalformedPqVerifier(5)),
            address(new MockPqVerifier(0xffffffff))
        ];
        LogHeads.HeadV2 memory head = _nextHead();
        bytes memory pq = _pqSign(head);
        bytes memory signature = _signWith(head, _signerKey(), pq);
        for (uint256 i = 0; i < slots.length; i++) {
            storePqVerifier(vault, slots[i]);
            vm.expectRevert(LogHeads.InvalidPqSignature.selector);
            logHeads.postV2{gas: 5_000_000}(head, signature, pq);
        }
        (uint64 latchedAt,,,,) = logHeads.latches(turn, 0);
        assertEq(latchedAt, 0);
    }

    /// The ECDSA half is checked first: under a verifier that refuses everything, another key's head fails on it.
    function test_ecdsaIsCheckedBeforeMlDsa() public {
        LogHeads.HeadV2 memory head = _nextHead();
        bytes memory pq = _pqSign(head);
        bytes memory wrong = _signWith(head, uint256(keccak256("not the enclave")), pq);
        _setPqVerifier(PqVerifier(address(new MockPqVerifier(0xffffffff))));
        vm.expectRevert(LogHeads.InvalidSigner.selector);
        logHeads.postV2(head, wrong, pq);
    }

    /// A forger of the ECDSA key posts an overtaking head that the honest enclave's heads cannot extend. Neither the
    /// release nor the key holder moves, and the governance fallback recovers: rotation off, the turns end, the
    /// timelock installs an operator and its enclave's pair, and the new epoch's heads start a chain of their own.
    function test_aForgedOvertakingHeadIsRecoveredThroughTheGovernanceFallback() public {
        LogHeads.HeadV2 memory first = _beat();
        vm.warp(block.timestamp + 30);
        LogHeads.HeadV2 memory forged = _nextHead();
        (forged.seq, forged.link) = (first.seq + 1000, keccak256("a history no member holds"));
        _postForged(forged);

        vm.warp(block.timestamp + 30);
        LogHeads.HeadV2 memory honest = _nextHead();
        (honest.seq, honest.link, honest.parentSeq, honest.parentLink) =
        (first.seq + 1, keccak256("the history the members hold"), first.seq, first.link);
        bytes memory pq = _pqSign(honest);
        bytes memory signature = _signWith(honest, _signerKey(), pq);
        vm.expectRevert(
            abi.encodeWithSelector(LogHeads.NotParent.selector, 1, first.seq, first.link, forged.seq, forged.link)
        );
        logHeads.postV2(honest, signature, pq);
        vm.expectRevert(LogHeads.InvalidPqSignature.selector);
        logHeads.verifyHead(1, FORGED);
        _assertVerified(first);
        assertEq(logHeads.headRelease(1), first.release, "the release stands");
        (address holder,) = logHeads.keyHolder();
        assertEq(holder, alice, "the key holder stands");

        _setRotation(false);
        vm.warp(schedule.turnsRunUntil() + 1);
        (address[] memory targets, bytes[] memory payloads) = _fallbackBatch(carol, 9, false);
        bytes32 salt = _scheduleBatch(targets, payloads);
        vm.warp(block.timestamp + GOVERNANCE_DELAY);
        _executeBatch(targets, payloads, salt);
        assertEq(registry.operatorInEffect().candidate, carol);
        uint256 enclaveKey = uint256(keccak256("carol's enclave"));
        privateKeyOf[vm.addr(enclaveKey)] = enclaveKey;
        bytes32 carolsKey = keccak256("carol's enclave's ML-DSA-65 key");
        vm.prank(address(governance));
        vault.setSigner(vm.addr(enclaveKey), carolsKey);
        assertEq(vault.signerEpoch(), 2);

        _postV1(5, keccak256("carol's first"), 0, bytes32(0), true);
        (uint64 seq, bytes32 link,,,) = logHeads.heads(2);
        assertEq(seq, 5, "the new epoch's chain starts from nothing");
        assertEq(link, keccak256("carol's first"));
        logHeads.verifyHead(2, pqSign(carolsKey, _v1Digest(5, keccak256("carol's first"), 0, bytes32(0))));
        (seq,,,,) = logHeads.verifiedHeads(2);
        assertEq(seq, 5);
    }

    // ── Helpers ──

    /// @dev The vault's current signer's ECDSA half for a v1 head of its current epoch posted with the ML-DSA half
    /// `pq`: over the head's digest bound to `pq`.
    function _v1Signature(uint64 seq, bytes32 link, uint64 parentSeq, bytes32 parentLink, bytes memory pq)
        internal
        view
        returns (bytes memory)
    {
        bytes32 digest = hybridHeadDigest(_v1Digest(seq, link, parentSeq, parentLink), keccak256(pq));
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(_signerKey(), digest);
        return abi.encodePacked(r, s, v);
    }

    function _v1Digest(uint64 seq, bytes32 link, uint64 parentSeq, bytes32 parentLink) internal view returns (bytes32) {
        return keccak256(
            abi.encodePacked(
                "engine.log-head.v1",
                uint64(block.chainid),
                address(vault),
                vault.signerEpoch(),
                seq,
                link,
                parentSeq,
                parentLink
            )
        );
    }

    /// @dev Posts a v1 head of the current epoch with the signer's ECDSA half, and its ML-DSA half or, `honest`
    /// false, a forged one.
    function _postV1(uint64 seq, bytes32 link, uint64 parentSeq, bytes32 parentLink, bool honest) internal {
        bytes memory pq =
            honest ? pqSign(vault.checkpointSignerPq(), _v1Digest(seq, link, parentSeq, parentLink)) : FORGED;
        logHeads.post(seq, link, parentSeq, parentLink, _v1Signature(seq, link, parentSeq, parentLink, pq), pq);
    }
}
