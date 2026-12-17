// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {PqCheck} from "./PqVerifier.sol";
import {Vault} from "./Vault.sol";

/// @title CheckpointStore
/// @notice Records the enclave's signed checkpoints for the vault that deploys it, which reads every root it
/// pays, claims and exits against from here. A checkpoint commits, beside its seq and state root and its
/// parent's, to the log behind it: the cumulative command prefix and the stamp of the command at its seq, the
/// digest of the inputs it consumed, the vault signer epoch and turn assignment it was signed under, the
/// command seal chain's link at its seq, and the root over the prefix points of its interval
/// (`engine.checkpoint.v3`).
/// @notice Only a checkpoint that extends the latest one, names it exactly as its parent, is signed under the
/// vault's signer epoch in force, and carries a stamp within `stampTolerance` of the block's time and no
/// earlier than its parent's commits, so concurrent instances, a rolled-back log and checkpoints banked to be
/// posted late are fenced. Each one is kept for good, every field with the signer that accepted it and the
/// block time it was posted at: a claim may prove against an older root, and nothing on chain can tell that
/// every approval in a root is paid.
/// @notice Each checkpoint carries both halves of the vault's signer pair: ECDSA over its digest, checked
/// first, and ML-DSA-65 over `engine.hybrid.v1 ‖ digest` under the epoch's PQ key, through the vault's
/// `pqVerifier`. Every epoch holds a key, a promoted standby key's pair included, and none accepts ECDSA alone.
/// @dev The vault deploys it in its constructor, right after its `ExitVerifier`, so it sits at the vault's
/// CREATE nonce 2. There is no admin and no upgrade: the vault reference and the tolerance are immutable.
contract CheckpointStore {
    /// @notice A checkpoint as posted. `stamp` is the stamp of the command at `seq` in milliseconds; `inputs`
    /// is the digest of the input counters it consumed; `epoch` is the vault signer epoch it was signed
    /// under; `turn`, `position`, `release` and `generation` are the turn assignment the enclave held, all
    /// zero while no turn runs; `prefix` is the cumulative command prefix after `seq`, `sealLink` the
    /// command seal chain's link at `seq`, and `points` the root over the interval's prefix points.
    struct Checkpoint {
        uint64 seq;
        bytes32 root;
        bool hasParent;
        uint64 parentSeq;
        bytes32 parentRoot;
        bytes32 prefix;
        uint64 stamp;
        bytes32 inputs;
        uint64 epoch;
        uint64 turn;
        uint16 position;
        bytes32 release;
        uint64 generation;
        bytes32 sealLink;
        bytes32 points;
    }

    /// @notice What a checkpoint keeps at its seq: its fields but the parent's, which the record at the
    /// parent's seq holds, the signer that accepted it, and `postedAt`, the block time it was posted at.
    struct Stored {
        bytes32 root;
        bytes32 prefix;
        bytes32 inputs;
        bytes32 sealLink;
        bytes32 points;
        bytes32 release;
        address signer;
        uint64 epoch;
        uint16 position;
        uint64 stamp;
        uint64 turn;
        uint64 generation;
        uint64 postedAt;
    }

    /// @dev The bounds on `stampTolerance`, in seconds.
    uint64 private constant MIN_STAMP_TOLERANCE = 60;
    uint64 private constant MAX_STAMP_TOLERANCE = 30 days;

    /// @notice The vault that deployed this store, whose signer, epoch, PQ key and exit a post is checked
    /// against, and whose address the digest binds.
    Vault public immutable vault;
    /// @notice Seconds a checkpoint's stamp may lie from the block's time, either way.
    uint64 public immutable stampTolerance;

    /// @notice Whether a checkpoint has been posted.
    bool public hasCheckpoint;
    /// @notice The latest checkpoint's seq, zero before the first.
    uint64 public latestSeq;
    /// @notice When the latest checkpoint was posted, or, before the first, when the store was deployed,
    /// with the vault.
    uint64 public lastCheckpointAt;
    /// @dev Every posted checkpoint, by seq; empty, with no signer, for a seq never posted.
    mapping(uint64 seq => Stored) private records;

    /// @notice Checkpoint `seq` committed `root`; `signature` is its ECDSA half.
    event CheckpointPosted(uint64 indexed seq, bytes32 root, bytes signature);

    error InvalidStampTolerance();
    error ExitActive();
    error CheckpointNotExtended();
    error CheckpointParentMismatch();
    error EpochNotCurrent(uint64 epoch, uint64 current);
    error StampOutOfBounds(uint64 stamp, uint256 blockTimestamp);
    error StampBeforeParent(uint64 stamp, uint64 parentStamp);
    error InvalidCheckpointSigner();
    error InvalidPqSignature();
    error UnknownCheckpoint();

    /// @param stampTolerance_ Seconds a stamp may lie from the block's time, from a minute to 30 days: 15 minutes in
    /// production, and as long as its warps on a development chain whose clock a scenario moves days ahead.
    constructor(uint64 stampTolerance_) {
        if (stampTolerance_ < MIN_STAMP_TOLERANCE || stampTolerance_ > MAX_STAMP_TOLERANCE) {
            revert InvalidStampTolerance();
        }
        vault = Vault(msg.sender);
        stampTolerance = stampTolerance_;
        lastCheckpointAt = uint64(block.timestamp);
    }

    /// @notice Anyone may relay an enclave checkpoint. A successful receipt must precede withdrawal signing.
    /// @param signature The signer's ECDSA signature over `checkpointDigest(checkpoint)`.
    /// @param pqSignature Its ML-DSA-65 signature over `engine.hybrid.v1 ‖ digest`, under the epoch's PQ key.
    /// @dev Reverts, checked in this order, once the vault's exit has started (`ExitActive`); unless the seq
    /// is above the latest (`CheckpointNotExtended`) and the parent is exactly the latest, or none before the
    /// first (`CheckpointParentMismatch`); unless `epoch` is the vault's signer epoch in force
    /// (`EpochNotCurrent`); unless the stamp lies within `stampTolerance` of the block's time either way
    /// (`StampOutOfBounds`) and is no earlier than the parent's (`StampBeforeParent`); unless the ECDSA
    /// signature recovers the vault's signer in force (`InvalidCheckpointSigner`), so none posts while the
    /// guardian has retired it; and unless the vault's `pqVerifier` accepts the ML-DSA-65 signature under the
    /// epoch's PQ key (`InvalidPqSignature`), as `PqCheck.accepts` judges it.
    function postCheckpoint(Checkpoint calldata checkpoint, bytes calldata signature, bytes calldata pqSignature)
        external
    {
        Vault vault_ = vault;
        _requireExtends(vault_, checkpoint);
        bytes32 digest = checkpointDigest(checkpoint);
        address signer = vault_.checkpointSigner();
        if (ECDSA.recover(digest, signature) != signer) revert InvalidCheckpointSigner();
        bytes32 keyId = vault_.signerPqAtEpoch(checkpoint.epoch);
        if (!PqCheck.accepts(vault_.pqVerifier(), keyId, digest, pqSignature)) {
            revert InvalidPqSignature();
        }
        _store(checkpoint, signer);
        emit CheckpointPosted(checkpoint.seq, checkpoint.root, signature);
    }

    /// @notice The digest both halves of a checkpoint's signature sign: `keccak256` of `engine.checkpoint.v3`,
    /// the chain id, the vault's address and every field of `checkpoint` in order, packed, 323 bytes in all.
    function checkpointDigest(Checkpoint calldata checkpoint) public view returns (bytes32) {
        return keccak256(
            bytes.concat(
                abi.encodePacked(
                    "engine.checkpoint.v3",
                    uint64(block.chainid),
                    address(vault),
                    checkpoint.seq,
                    checkpoint.root,
                    checkpoint.hasParent,
                    checkpoint.parentSeq,
                    checkpoint.parentRoot,
                    checkpoint.prefix
                ),
                abi.encodePacked(
                    checkpoint.stamp,
                    checkpoint.inputs,
                    checkpoint.epoch,
                    checkpoint.turn,
                    checkpoint.position,
                    checkpoint.release,
                    checkpoint.generation,
                    checkpoint.sealLink,
                    checkpoint.points
                )
            )
        );
    }

    /// @notice The latest checkpoint's root, zero before the first.
    function latestRoot() external view returns (bytes32) {
        return records[latestSeq].root;
    }

    /// @notice Whether checkpoint `seq` has been posted.
    function hasCheckpointAt(uint64 seq) external view returns (bool) {
        return records[seq].signer != address(0);
    }

    /// @notice Checkpoint `seq`'s root, zero if it was never posted.
    function checkpointRoots(uint64 seq) external view returns (bytes32) {
        return records[seq].root;
    }

    /// @notice The signer that accepted checkpoint `seq`, unchanged by later rotations; zero if it was never
    /// posted.
    function checkpointSignerAt(uint64 seq) external view returns (address) {
        return records[seq].signer;
    }

    /// @notice The signer epoch checkpoint `seq` was signed under; zero if it was never posted.
    function checkpointEpochAt(uint64 seq) external view returns (uint64) {
        return records[seq].epoch;
    }

    /// @notice Everything checkpoint `seq` keeps, all zero if it was never posted.
    function checkpointAt(uint64 seq) external view returns (Stored memory) {
        return records[seq];
    }

    /// @notice Checkpoint `seq`'s root and signer epoch, for the vault's payouts and claims.
    /// @dev Reverts `UnknownCheckpoint` if it was never posted.
    function rootAt(uint64 seq) external view returns (bytes32 root, uint64 epoch) {
        Stored storage record = records[seq];
        if (record.signer == address(0)) revert UnknownCheckpoint();
        return (record.root, record.epoch);
    }

    /// @dev Reverts unless `checkpoint` may extend the latest, as `postCheckpoint` states, but for its
    /// signatures.
    function _requireExtends(Vault vault_, Checkpoint calldata checkpoint) private view {
        if (vault_.exitStartedAt() != 0) revert ExitActive();
        bool posted = hasCheckpoint;
        uint64 latest = latestSeq;
        Stored storage parent = records[latest];
        if (posted && checkpoint.seq <= latest) revert CheckpointNotExtended();
        if (checkpoint.hasParent != posted || checkpoint.parentSeq != latest || checkpoint.parentRoot != parent.root) {
            revert CheckpointParentMismatch();
        }
        uint64 epoch = vault_.signerEpoch();
        if (checkpoint.epoch != epoch) revert EpochNotCurrent(checkpoint.epoch, epoch);
        uint256 nowMs = block.timestamp * 1000;
        uint256 toleranceMs = uint256(stampTolerance) * 1000;
        if (uint256(checkpoint.stamp) + toleranceMs < nowMs || checkpoint.stamp > nowMs + toleranceMs) {
            revert StampOutOfBounds(checkpoint.stamp, block.timestamp);
        }
        if (posted && checkpoint.stamp < parent.stamp) revert StampBeforeParent(checkpoint.stamp, parent.stamp);
    }

    /// @dev Records `checkpoint`, accepted by `signer`, as the latest.
    function _store(Checkpoint calldata checkpoint, address signer) private {
        Stored storage record = records[checkpoint.seq];
        record.root = checkpoint.root;
        record.prefix = checkpoint.prefix;
        record.inputs = checkpoint.inputs;
        record.sealLink = checkpoint.sealLink;
        record.points = checkpoint.points;
        record.release = checkpoint.release;
        (record.signer, record.epoch, record.position) = (signer, checkpoint.epoch, checkpoint.position);
        (record.stamp, record.turn, record.generation, record.postedAt) =
        (checkpoint.stamp, checkpoint.turn, checkpoint.generation, uint64(block.timestamp));
        (hasCheckpoint, latestSeq, lastCheckpointAt) = (true, checkpoint.seq, uint64(block.timestamp));
    }
}
