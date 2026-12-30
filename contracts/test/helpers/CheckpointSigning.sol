// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {TimelockController} from "@openzeppelin-contracts/governance/TimelockController.sol";

import {CheckpointHolds} from "../../src/CheckpointHolds.sol";
import {CheckpointStore} from "../../src/CheckpointStore.sol";
import {PqVerifier} from "../../src/PqVerifier.sol";
import {Vault} from "../../src/Vault.sol";
import {VM} from "../mocks/MockPqVerifier.sol";
import {Vaults} from "./Vaults.sol";

// The stamp tolerance the vault tests deploy with: production's 15 minutes.
uint64 constant STAMP_TOLERANCE = 15 minutes;
// The challenge window the vault tests deploy with: production's 60 minutes.
uint64 constant CHALLENGE_WINDOW = 60 minutes;
// The cap's share the vault tests deploy with: the whole of the vault, so it binds only where a test lowers it.
uint16 constant YOUNG_CAP_BPS = 10_000;
// How long a checkpoint is young in the vault tests: production's day.
uint64 constant YOUNG_FOR = 1 days;
// The interval cap the vault tests deploy with: production's 16^5 commands.
uint64 constant MAX_INTERVAL = 1_048_576;
// The holds of a vault whose checkpoints no challenge holds, which the vault tests deploy unless they test holds.
CheckpointHolds constant NO_HOLDS = CheckpointHolds(address(0));

/// @notice The checkpoint store's terms the vault tests deploy with, naming no holds.
function checkpointTerms() pure returns (CheckpointStore.Terms memory) {
    return CheckpointStore.Terms(STAMP_TOLERANCE, CHALLENGE_WINDOW, YOUNG_CAP_BPS, YOUNG_FOR, NO_HOLDS, MAX_INTERVAL);
}

/// @notice A vault under the vault tests' terms and no dispute contract. A deployment that reverts ends its test, so a
/// test of a refusal keeps this call as its last statement.
function newVault(
    IERC20 usdc,
    address signer,
    bytes32 signerPq,
    PqVerifier verifier,
    TimelockController governance,
    address guardian,
    uint64 exitPeriod,
    uint64 claimWindow,
    uint64 staleAfter
) returns (Vault) {
    return Vaults.deploy(
        usdc,
        signer,
        signerPq,
        verifier,
        governance,
        guardian,
        exitPeriod,
        claimWindow,
        staleAfter,
        checkpointTerms(),
        new address[](0)
    );
}

/// @notice Moves the block's time past the challenge window of a checkpoint posted now, so a withdrawal or claim
/// proven against it pays.
function pastWindow() {
    VM.warp(block.timestamp + CHALLENGE_WINDOW);
}

/// @notice The `engine.checkpoint.v3` checkpoint at `seq` with `root` that extends `vault`'s latest: stamped at
/// the block's time in milliseconds, under the signer epoch in force, with a turn assignment and log digests of
/// its own, all nonzero, so a field the digest left out would show.
function nextCheckpoint(Vault vault, uint64 seq, bytes32 root) view returns (CheckpointStore.Checkpoint memory c) {
    CheckpointStore store = vault.checkpointStore();
    (c.seq, c.root) = (seq, root);
    (c.hasParent, c.parentSeq, c.parentRoot) = (store.hasCheckpoint(), store.latestSeq(), store.latestRoot());
    c.prefix = keccak256(abi.encode("prefix", seq));
    c.stamp = uint64(block.timestamp * 1000);
    c.inputs = keccak256(abi.encode("inputs", seq));
    c.epoch = vault.signerEpoch();
    (c.turn, c.position, c.release, c.generation) = (seq / 2 + 1, uint16(seq % 3), keccak256(abi.encode("release")), 7);
    c.sealLink = keccak256(abi.encode("seal link", seq));
    c.points = keccak256(abi.encode("points", seq));
}

/// @notice What `c`'s digest for the vault at `vault` hashes, packed field by field as the node signs it: 323 bytes.
function checkpointPreimage(address vault, CheckpointStore.Checkpoint memory c) view returns (bytes memory) {
    return bytes.concat(
        abi.encodePacked(
            "engine.checkpoint.v3",
            uint64(block.chainid),
            vault,
            c.seq,
            c.root,
            c.hasParent,
            c.parentSeq,
            c.parentRoot,
            c.prefix
        ),
        abi.encodePacked(c.stamp, c.inputs, c.epoch, c.turn, c.position, c.release, c.generation, c.sealLink, c.points)
    );
}

/// @notice The digest of `c` for the vault at `vault`.
function checkpointDigestOf(address vault, CheckpointStore.Checkpoint memory c) view returns (bytes32) {
    return keccak256(checkpointPreimage(vault, c));
}

/// @notice `key`'s ECDSA signature over `c`'s digest for the vault at `vault`.
function signCheckpoint(address vault, CheckpointStore.Checkpoint memory c, uint256 key) view returns (bytes memory) {
    (uint8 v, bytes32 r, bytes32 s) = VM.sign(key, checkpointDigestOf(vault, c));
    return abi.encodePacked(r, s, v);
}

/// @notice Posts `nextCheckpoint(vault, seq, root)` to `vault`'s store, signed by `key`, with no ML-DSA half: for a
/// vault whose verifier accepts every one.
function postNextCheckpoint(Vault vault, uint64 seq, bytes32 root, uint256 key) {
    CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, seq, root);
    vault.checkpointStore().postCheckpoint(c, signCheckpoint(address(vault), c, key), "");
}
