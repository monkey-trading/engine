// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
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
/// @notice Nothing proven against a checkpoint pays until its challenge window, counted from its posting, has
/// passed, so a proof or challenge can land first. What the vault pays in withdrawals and distribution claims
/// against checkpoints younger than `youngFor` together stays within `youngCapBps` of its USDC per rolling 24
/// hours, kept in hourly buckets so each payment counts for 24 to 25 hours; past it, such a payment waits until its
/// checkpoint is `youngFor` old. The exit
/// takes the latest checkpoint whose window has passed, and its period counts from that checkpoint's posting.
/// @dev The vault deploys it in its constructor, right after its `ExitVerifier`, so it sits at the vault's
/// CREATE nonce 2. There is no admin and no upgrade: the vault reference and the terms are immutable.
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

    /// @notice What the vault deploys the store with, in seconds but for `youngCapBps`.
    /// @param stampTolerance How far a checkpoint's stamp may lie from the block's time, either way.
    /// @param challengeWindow How long after a checkpoint's posting nothing proven against it pays.
    /// @param youngCapBps The share of the vault's USDC, in basis points, that withdrawals and distribution
    /// claims against young checkpoints may take together per rolling 24 hours.
    /// @param youngFor How long after its posting a checkpoint is young.
    struct Terms {
        uint64 stampTolerance;
        uint64 challengeWindow;
        uint16 youngCapBps;
        uint64 youngFor;
    }

    /// @notice A posting, in order: the checkpoint's seq and the block time it was posted at.
    struct Posting {
        uint64 seq;
        uint64 postedAt;
    }

    /// @notice What payments against young checkpoints took within one hour, `hour` counted from the Unix epoch.
    struct Bucket {
        uint64 hour;
        uint192 paid;
    }

    /// @dev The bounds on the terms, in seconds but for the share. A window shorter than an authorization's
    /// day leaves the authorization time to pay; a young checkpoint stays young past its window, at most a week.
    uint64 private constant MIN_STAMP_TOLERANCE = 60;
    uint64 private constant MAX_STAMP_TOLERANCE = 30 days;
    uint64 private constant MIN_CHALLENGE_WINDOW = 1;
    uint64 private constant MAX_CHALLENGE_WINDOW = 12 hours;
    uint64 private constant MAX_YOUNG_FOR = 7 days;
    uint16 private constant BPS = 10_000;
    /// @dev The cap's rolling period in hourly buckets: this hour's and the 24 before it, so a payment counts until
    /// the 25th hour after the hour it was made in begins, never less than 24 hours.
    uint256 private constant CAP_BUCKET = 1 hours;
    uint256 private constant CAP_BUCKETS = 25;

    /// @notice The vault that deployed this store, whose signer, epoch, PQ key and exit a post is checked
    /// against, and whose address the digest binds.
    Vault public immutable vault;
    /// @notice The vault's USDC, whose balance the cap is a share of.
    IERC20 public immutable usdc;
    /// @notice Seconds a checkpoint's stamp may lie from the block's time, either way.
    uint64 public immutable stampTolerance;
    /// @notice Seconds after a checkpoint's posting before a withdrawal or claim proven against it pays.
    uint64 public immutable challengeWindow;
    /// @notice Basis points of the vault's USDC that payments against young checkpoints may take per rolling 24
    /// hours.
    uint16 public immutable youngCapBps;
    /// @notice Seconds after its posting during which a checkpoint is young, so payments against it are capped.
    uint64 public immutable youngFor;
    /// @notice When the store was deployed, with the vault: the exit's base while no checkpoint is past its window.
    uint64 public immutable deployedAt;

    /// @notice Whether a checkpoint has been posted.
    bool public hasCheckpoint;
    /// @notice The latest checkpoint's seq, zero before the first.
    uint64 public latestSeq;
    /// @notice When the latest checkpoint was posted, or, before the first, when the store was deployed,
    /// with the vault.
    uint64 public lastCheckpointAt;
    /// @dev Every posted checkpoint, by seq; empty, with no signer, for a seq never posted.
    mapping(uint64 seq => Stored) private records;
    /// @dev Every posting in order, whose times never fall, for the search for the latest past its window.
    Posting[] private postings;
    /// @dev The rolling period's payments against young checkpoints, at `hour % CAP_BUCKETS`.
    Bucket[CAP_BUCKETS] private buckets;

    /// @notice Checkpoint `seq` committed `root`; `signature` is its ECDSA half.
    event CheckpointPosted(uint64 indexed seq, bytes32 root, bytes signature);

    error InvalidStampTolerance();
    error InvalidChallengeTerms();
    error NotVault();
    /// @notice Nothing proven against checkpoint `seq` pays before `payableFrom`, when its window ends.
    error ChallengeWindowOpen(uint64 seq, uint256 payableFrom);
    /// @notice Payments against young checkpoints have taken their cap; one against checkpoint `seq` pays from
    /// `uncappedFrom`, when it is no longer young.
    error YoungCheckpointCapReached(uint64 seq, uint256 uncappedFrom);
    error ExitActive();
    error CheckpointNotExtended();
    error CheckpointParentMismatch();
    error EpochNotCurrent(uint64 epoch, uint64 current);
    error StampOutOfBounds(uint64 stamp, uint256 blockTimestamp);
    error StampBeforeParent(uint64 stamp, uint64 parentStamp);
    error InvalidCheckpointSigner();
    error InvalidPqSignature();
    error UnknownCheckpoint();
    error InvalidSignerEpoch();
    error NoSigner();
    error ExitNotDue(uint256 dueAt);

    /// @param usdc_ The vault's USDC.
    /// @param terms The stamp tolerance, from a minute to 30 days: 15 minutes in production, and as long as its
    /// warps on a development chain whose clock a scenario moves days ahead; the challenge window, from a second
    /// to 12 hours; the cap's share, from one basis point to the whole; and how long a checkpoint is young, longer
    /// than the window and at most 7 days.
    constructor(IERC20 usdc_, Terms memory terms) {
        if (terms.stampTolerance < MIN_STAMP_TOLERANCE || terms.stampTolerance > MAX_STAMP_TOLERANCE) {
            revert InvalidStampTolerance();
        }
        if (
            terms.challengeWindow < MIN_CHALLENGE_WINDOW || terms.challengeWindow > MAX_CHALLENGE_WINDOW
                || terms.youngCapBps == 0 || terms.youngCapBps > BPS || terms.youngFor <= terms.challengeWindow
                || terms.youngFor > MAX_YOUNG_FOR
        ) revert InvalidChallengeTerms();
        vault = Vault(msg.sender);
        usdc = usdc_;
        stampTolerance = terms.stampTolerance;
        challengeWindow = terms.challengeWindow;
        youngCapBps = terms.youngCapBps;
        youngFor = terms.youngFor;
        deployedAt = uint64(block.timestamp);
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

    /// @notice Checkpoint `seq`'s root and signer epoch.
    /// @dev Reverts `UnknownCheckpoint` if it was never posted.
    function rootAt(uint64 seq) external view returns (bytes32 root, uint64 epoch) {
        Stored storage record = _known(seq);
        return (record.root, record.epoch);
    }

    /// @notice The root a claim proves against (`Vault.claimRoot`): checkpoint `seq`'s, once its challenge window
    /// has passed, while the signer epoch it was signed under is still the vault's and its signer not retired.
    /// @dev Reverts, in this order, `UnknownCheckpoint` if it was never posted, `InvalidSignerEpoch` once its epoch
    /// has ended, `NoSigner` while the guardian has retired the signer, and `ChallengeWindowOpen` inside its window:
    /// a refusal no wait ends before one that waiting does.
    function claimRoot(uint64 seq) external view returns (bytes32) {
        Stored storage record = _known(seq);
        _requireClaimable(record);
        _requirePastWindow(seq, record);
        return record.root;
    }

    /// @notice When the challenge window of checkpoint `seq` ends, from which a withdrawal or claim proven
    /// against it pays; zero if it was never posted.
    function payableFrom(uint64 seq) external view returns (uint256) {
        Stored storage record = records[seq];
        return record.signer == address(0) ? 0 : uint256(record.postedAt) + challengeWindow;
    }

    /// @notice When checkpoint `seq` stops being young, from which the cap no longer counts payments against it;
    /// zero if it was never posted.
    function uncappedFrom(uint64 seq) external view returns (uint256) {
        Stored storage record = records[seq];
        return record.signer == address(0) ? 0 : uint256(record.postedAt) + youngFor;
    }

    /// @notice USDC base units that payments against young checkpoints may still take now.
    function youngCapRoom() external view returns (uint256) {
        (uint256 paid,, uint256 cap) = _youngCap();
        return cap > paid ? cap - paid : 0;
    }

    /// @notice The root a withdrawal or distribution claim proven against checkpoint `seq` checks its proof against,
    /// whatever its window: the vault reads it first and calls `spend` once every other check has passed, so a
    /// refusal no wait ends is named before the window and the cap. A distribution claim (`claim`) also needs the
    /// checkpoint's signer epoch in force and a signer, as `claimRoot` does; a withdrawal's authorization answers
    /// for both.
    /// @dev Reverts `UnknownCheckpoint` if it was never posted, then, for a claim, `InvalidSignerEpoch` and
    /// `NoSigner` as `claimRoot` does.
    function paymentRoot(uint64 seq, bool claim) external view returns (bytes32) {
        Stored storage record = _known(seq);
        if (claim) _requireClaimable(record);
        return record.root;
    }

    /// @notice Admits a payment of `amount` USDC base units proven against checkpoint `seq`: only the vault calls
    /// it, for each withdrawal and distribution claim, right before it pays.
    /// @dev Reverts `NotVault` for any other caller, `UnknownCheckpoint` if the checkpoint was never posted,
    /// `ChallengeWindowOpen` inside its window, and `YoungCheckpointCapReached` past the cap (`_takeYoungCap`).
    function spend(uint64 seq, uint256 amount) external {
        if (msg.sender != address(vault)) revert NotVault();
        Stored storage record = _known(seq);
        _requirePastWindow(seq, record);
        _takeYoungCap(seq, record, amount);
    }

    /// @notice The checkpoint an exit starting now takes, the latest whose challenge window has passed, once
    /// `exitPeriod` has passed since its posting, or, while none has, since the store's deployment.
    /// @dev Reverts `ExitNotDue` naming when that is.
    function exitCheckpoint(uint64 exitPeriod) external view returns (bool found, uint64 seq, bytes32 root) {
        uint64 since;
        (found, seq, root, since) = latestPastWindow();
        uint256 dueAt = uint256(since) + exitPeriod;
        if (block.timestamp < dueAt) revert ExitNotDue(dueAt);
    }

    /// @notice The latest checkpoint whose challenge window has passed, which the exit takes, with `since` its
    /// posting time; none before one has, with `since` the store's deployment.
    function latestPastWindow() public view returns (bool found, uint64 seq, bytes32 root, uint64 since) {
        if (block.timestamp >= challengeWindow) {
            uint256 index;
            (found, index) = _lastPostedBy(block.timestamp - challengeWindow);
            if (found) {
                Posting memory posting = postings[index];
                return (true, posting.seq, records[posting.seq].root, posting.postedAt);
            }
        }
        return (false, 0, 0, deployedAt);
    }

    /// @dev The record of checkpoint `seq`, reverting `UnknownCheckpoint` if it was never posted.
    function _known(uint64 seq) private view returns (Stored storage record) {
        record = records[seq];
        if (record.signer == address(0)) revert UnknownCheckpoint();
    }

    /// @dev Reverts `InvalidSignerEpoch` once the signer epoch of the checkpoint of record `record` has ended, and
    /// `NoSigner` while the guardian has retired the signer.
    function _requireClaimable(Stored storage record) private view {
        if (record.epoch != vault.signerEpoch()) revert InvalidSignerEpoch();
        if (vault.checkpointSigner() == address(0)) revert NoSigner();
    }

    /// @dev Reverts `ChallengeWindowOpen` while checkpoint `seq`, of record `record`, is inside its window.
    function _requirePastWindow(uint64 seq, Stored storage record) private view {
        uint256 payableFrom_ = uint256(record.postedAt) + challengeWindow;
        if (block.timestamp < payableFrom_) revert ChallengeWindowOpen(seq, payableFrom_);
    }

    /// @dev Counts a payment of `amount` against checkpoint `seq`, of record `record`, against the cap while the
    /// checkpoint is young. Reverts `YoungCheckpointCapReached` when it would take the rolling period's payments
    /// against young checkpoints past `youngCapBps` of what the vault would hold without them: its USDC now plus
    /// those payments, which is its USDC at the period's start but for what deposits brought in and payments
    /// against older checkpoints took out since. A payment the vault's USDC cannot cover is left to its transfer
    /// to refuse, so the reason is the shortfall.
    function _takeYoungCap(uint64 seq, Stored storage record, uint256 amount) private {
        uint256 matureAt = uint256(record.postedAt) + youngFor;
        if (block.timestamp >= matureAt) return;
        (uint256 paid, uint256 held, uint256 cap) = _youngCap();
        if (paid + amount > cap && amount <= held) revert YoungCheckpointCapReached(seq, matureAt);
        uint256 hour = block.timestamp / CAP_BUCKET;
        Bucket storage bucket = buckets[hour % CAP_BUCKETS];
        if (bucket.hour != hour) (bucket.hour, bucket.paid) = (uint64(hour), 0);
        bucket.paid += uint192(amount);
    }

    /// @dev What payments against young checkpoints took in the rolling period, this hour's bucket and the 24
    /// before it, the vault's USDC now, and the cap: `youngCapBps` of the two together, rounded down.
    function _youngCap() private view returns (uint256 paid, uint256 held, uint256 cap) {
        uint256 hour = block.timestamp / CAP_BUCKET;
        for (uint256 i; i < CAP_BUCKETS; ++i) {
            Bucket memory bucket = buckets[i];
            if (uint256(bucket.hour) + CAP_BUCKETS > hour) paid += bucket.paid;
        }
        held = usdc.balanceOf(address(vault));
        cap = (held + paid) * youngCapBps / BPS;
    }

    /// @dev The index of the latest posting at or before `time`, if any: a doubling search back from the latest,
    /// then a binary search, so it reads a few postings when the latest are recent and logarithmically many
    /// however many were posted since.
    function _lastPostedBy(uint256 time) private view returns (bool found, uint256 index) {
        // Every posting from `high` on is later than `time`.
        uint256 high = postings.length;
        uint256 step = 1;
        while (high > 0) {
            uint256 low = high > step ? high - step : 0;
            if (postings[low].postedAt <= time) {
                while (high - low > 1) {
                    uint256 middle = (low + high) / 2;
                    if (postings[middle].postedAt <= time) low = middle;
                    else high = middle;
                }
                return (true, low);
            }
            (high, step) = (low, step * 2);
        }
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
        postings.push(Posting(checkpoint.seq, uint64(block.timestamp)));
    }
}
