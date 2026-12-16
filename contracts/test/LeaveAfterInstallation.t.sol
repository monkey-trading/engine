// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {LogHeads, hybridHeadDigest} from "../src/LogHeads.sol";
import {OperatorRegistry} from "../src/OperatorRegistry.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {encodingPqVerifier} from "./mocks/MockPqVerifier.sol";

/// A member whose turn an installation ended may leave. Alice takes her turn, so the signer epoch's newest
/// v2 head names her release; the timelock then turns rotation off and installs the deployment's operator,
/// keeping the vault's signer, so v1 heads follow in the same epoch; rotation resumes and bob is drawn for
/// a later turn. `holdsTurn` reads neither alice's ended turn nor the release of a head signed before that
/// turn began as holding the keys, as `LogHeads.keyHolder` does not, and still holds the member whose
/// release signs a head since.
contract LeaveAfterInstallationTest is LivenessTest {
    uint64 internal later;

    function setUp() public {
        _deployLiveness();
        _startTurn();
        _beat();
        assertEq(logHeads.headRelease(vault.signerEpoch()), registry.candidateOf(alice).release);

        vm.warp(schedule.boundary(turn + 1));
        _setRotation(false);
        _govern(
            address(registry),
            abi.encodeCall(
                OperatorRegistry.installOperator, (deployerKey, deployerKey, _pqKeyId(deployerKey), _digest(0), CONFIG)
            )
        );
        assertEq(registry.operatorGeneration(), 0);
        _postV1();
        assertEq(_heldHead().signedAt, 0, "the newest head is a v1 head");

        _setRotation(true);
        later = _nextTurn() + 1;
        _relayPicking(later, setId, bob);
        assertEq(_draw(later), bob);
        assertEq(schedule.registryTurn(), later, "drawn while the registry named its own operator");
    }

    /// @dev Posts the next `engine.log-head.v1` head of the vault's signer epoch, signed by its signer.
    function _postV1() internal {
        (uint64 heldSeq, bytes32 heldLink,,,) = logHeads.heads(vault.signerEpoch());
        uint64 seq = heldSeq + 1;
        bytes32 link = keccak256(abi.encode("v1 link", seq));
        bytes32 digest = keccak256(
            abi.encodePacked(
                "engine.log-head.v1",
                uint64(block.chainid),
                address(vault),
                vault.signerEpoch(),
                seq,
                link,
                heldSeq,
                heldLink
            )
        );
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(_signerKey(), hybridHeadDigest(digest, keccak256(UNCHECKED_PQ)));
        logHeads.post(seq, link, heldSeq, heldLink, abi.encodePacked(r, s, v), UNCHECKED_PQ);
    }

    /// Before bob's turn starts, alice's ended turn holds no one: bob, its member, holds his, the installed
    /// operator stays as the operator in effect, and alice leaves.
    function test_AMemberOfATurnAnInstallationEndedMayLeaveBeforeTheNextTurn() public {
        assertFalse(registry.holdsTurn(alice));
        assertTrue(registry.holdsTurn(bob));
        vm.prank(alice);
        registry.deregister();
        assertEq(registry.operatorInEffect().candidate, deployerKey);
    }

    /// Once bob's turn starts, the release of alice's head, signed before it began, names no key holder:
    /// `keyHolder` names the installed operator, and alice leaves while bob has yet to take his turn.
    function test_AStaleHeadReleaseHoldsNoOneOnceTheNextTurnStarts() public {
        vm.warp(schedule.boundary(later));
        assertEq(registry.operatorInEffect().candidate, bob);
        (address holder,) = logHeads.keyHolder();
        assertEq(holder, deployerKey);
        assertEq(logHeads.freshRelease(), bytes32(0), "alice's head was signed before bob's turn began");
        assertFalse(registry.holdsTurn(alice));
        vm.prank(alice);
        registry.deregister();
    }

    /// A v2 head from alice's release signed once bob's turn has started changes no release but makes hers fresh,
    /// so it is verified as it posts: one whose ML-DSA half fails reverts, and she may still leave.
    function test_AFreshHeadIsVerifiedBeforeItHoldsItsOwner() public {
        vm.prank(address(governance));
        vault.setPqVerifier(encodingPqVerifier());
        vm.warp(schedule.boundary(later) + 30);
        LogHeads.HeadV2 memory head = _nextHead();
        (head.turn, head.position, head.release, head.generation) = (turn, 0, registry.candidateOf(alice).release, 1);
        assertEq(logHeads.headRelease(vault.signerEpoch()), head.release, "the release the verified head names");
        // A forger of the ECDSA key alone signs the head bound to a half it made up.
        bytes memory forged = "not an ML-DSA-65 signature";
        bytes memory signature = _signWith(head, _signerKey(), forged);
        vm.expectRevert(LogHeads.InvalidPqSignature.selector);
        logHeads.postV2(head, signature, forged);
        assertEq(logHeads.freshRelease(), bytes32(0));
        assertFalse(registry.holdsTurn(alice));
        _post(head);
        assertEq(logHeads.freshRelease(), registry.candidateOf(alice).release);
        assertTrue(registry.holdsTurn(alice));
    }

    /// A v2 head from alice's release signed once bob's turn has started, which binds no assignment of it,
    /// names her the key holder: she cannot leave.
    function test_AFreshHeadOfAReleaseHoldsItsOwner() public {
        vm.warp(schedule.boundary(later) + 30);
        LogHeads.HeadV2 memory head = _nextHead();
        (head.turn, head.position, head.release, head.generation) = (turn, 0, registry.candidateOf(alice).release, 1);
        _post(head);
        (address holder,) = logHeads.keyHolder();
        assertEq(holder, alice);
        assertEq(logHeads.freshRelease(), registry.candidateOf(alice).release);
        assertTrue(registry.holdsTurn(alice));
        vm.prank(alice);
        vm.expectRevert(OperatorRegistry.OperatorCannotLeave.selector);
        registry.deregister();
    }
}
