// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {CheckpointStore} from "../../src/CheckpointStore.sol";
import {FaultProof} from "../../src/FaultProof.sol";
import {LogHeads, hybridHeadDigest} from "../../src/LogHeads.sol";
import {pqSign} from "../mocks/MockPqVerifier.sol";
import {checkpointDigestOf, nextCheckpoint} from "./CheckpointSigning.sol";
import {LivenessTest} from "./LivenessTest.sol";

/// @notice The liveness fixture with alice's turn in effect and her first head posted, and helpers that sign the
/// artefacts `FaultProof.strike` takes under the vault's signer epochs, commit to a proof and settle its reward.
abstract contract StrikeTest is LivenessTest {
    address internal prover = makeAddr("prover");
    address internal payee = makeAddr("payee");
    address internal copier = makeAddr("copier");
    CheckpointStore internal store;

    function setUp() public virtual {
        _deployLiveness();
        store = vault.checkpointStore();
        _startTurn();
        // Alice takes the turn: her first head binds her assignment under the vault's first epoch.
        _beat();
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

    /// @dev The private key of signer epoch `epoch`'s signer, or of the one in force for an epoch not begun.
    function _keyOf(uint64 epoch) internal view returns (uint256) {
        address signer = vault.signerAtEpoch(epoch);
        return privateKeyOf[signer == address(0) ? vault.signerAtEpoch(vault.signerEpoch()) : signer];
    }

    function pqSignOf(uint64 epoch, bytes32 digest) internal view returns (bytes memory) {
        return pqSign(vault.signerPqAtEpoch(epoch), digest);
    }
}
