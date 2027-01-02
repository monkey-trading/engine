// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {CheckpointHolds} from "./CheckpointHolds.sol";
import {PqCheck} from "./PqVerifier.sol";
import {Vault} from "./Vault.sol";

/// @title CheckpointStore
/// @notice Records the enclave's signed checkpoints for the vault that deploys it, which reads every root it
/// pays, claims and exits against from here. A checkpoint commits, beside its seq and state root and its
/// parent's, to the log behind it: the cumulative command prefix and the stamp of the command at its seq, the
/// digest of the inputs it consumed, the vault signer epoch and turn assignment it was signed under, the
/// command seal chain's link at its seq, and the root over the prefix points of its interval
/// (`engine.checkpoint.v3`).
/// @notice Only a checkpoint that extends the latest one, names it exactly as its parent, covers at most `maxInterval`
/// commands after it, is signed under the vault's signer epoch in force, and carries a stamp within `stampTolerance` of
/// the block's time and no earlier than its parent's commits, so concurrent instances, a rolled-back log and checkpoints
/// banked to be posted late are fenced. A checkpoint of exactly `maxInterval` commands may carry an older stamp: after
/// a posting delay, the trading server posts what it wrote as a chain of such checkpoints, oldest first, and the newest
/// link meets the bound. The cap keeps a replay dispute's dissection of a checkpoint's commands to five rounds of 16.
/// Each one is kept for good, every field with the signer that accepted it and the block time it was posted at: a claim
/// may prove against an older root, and nothing on chain can tell that every approval in a root is paid.
/// @notice Each checkpoint carries both halves of the vault's signer pair: ECDSA over its digest, checked
/// first, and ML-DSA-65 over `engine.hybrid.v1 ‖ digest` under the epoch's PQ key, through the vault's
/// `pqVerifier`. Every epoch holds a key, a promoted standby key's pair included, and none accepts ECDSA alone.
/// @notice Nothing proven against a checkpoint pays until it is settled: its challenge window, counted from its
/// posting, has passed, so a proof or challenge can land first, and no challenge holds it or an earlier checkpoint
/// (`holds`). A dispute contract holds a checkpoint by a challenge it opened inside the checkpoint's window, and the hold
/// lasts until the challenge resolves. What the vault pays in withdrawals and distribution claims against checkpoints
/// younger than `youngFor` together stays within `youngCapBps` of its USDC per rolling 24 hours, kept in hourly buckets
/// so each payment counts for 24 to 25 hours; past it, such a payment waits until its checkpoint is `youngFor` old. The
/// exit takes the latest settled checkpoint, and its period counts from the posting of the latest checkpoint whose
/// window has passed, held or not, so a hold alone never brings the exit closer.
/// @notice Strikes: the vault's dispute contracts, named at deployment, to which the vault's timelock may add and
/// from which nothing is removed (`isDisputeContract`), strike a signer epoch whose key they proved signed what the
/// log does not support, or whose challenged commands were not published (`strike`). The epoch's checkpoints that are
/// not settled are refused with every checkpoint after them, and the latest checkpoint moves back to the last one left.
/// When the proven key is the vault's current signer, or the strike refused any checkpoint, the vault retires its
/// current signer, and withdrawals and claims pause until a checkpoint of a later signer epoch is settled. A strike
/// refuses only checkpoints that are not settled, which nothing has paid against, so it never moves back past one a
/// payment proved against.
/// @dev The vault deploys it in its constructor, right after its `ExitVerifier`, so it sits at the vault's
/// CREATE nonce 2. There is no admin and no upgrade: the vault reference and the terms are immutable, and the
/// dispute contracts only grow.
contract CheckpointStore {
    /// @notice A checkpoint as posted. `stamp` is the stamp of the command at `seq` in milliseconds; `inputs`
    /// is the digest of the input counters it consumed; `epoch` is the vault signer epoch it was signed
    /// under; `turn`, `position`, `release` and `generation` are the turn assignment the enclave held, while
    /// no turn runs a zero turn and position beside the release and generation its keys are sealed in;
    /// `prefix` is the cumulative command prefix after `seq`, `sealLink` the command seal chain's link at
    /// `seq`, and `points` the root over the interval's prefix points.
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

    /// @notice What the vault deploys the store with, its times in seconds.
    /// @param stampTolerance How far a checkpoint's stamp may lie from the block's time, either way.
    /// @param challengeWindow How long after a checkpoint's posting nothing proven against it pays.
    /// @param youngCapBps The share of the vault's USDC, in basis points, that withdrawals and distribution
    /// claims against young checkpoints may take together per rolling 24 hours.
    /// @param youngFor How long after its posting a checkpoint is young.
    /// @param holds The vault's holds, deployed after the vault at an address its deployer predicts; zero for a vault
    /// whose checkpoints no challenge holds, where every checkpoint past its window is settled.
    /// @param maxInterval The most commands a checkpoint covers after its parent's, or from the log's first command for
    /// one with no parent: 16^5 in production, so a dispute dissects them in five rounds of 16.
    struct Terms {
        uint64 stampTolerance;
        uint64 challengeWindow;
        uint16 youngCapBps;
        uint64 youngFor;
        CheckpointHolds holds;
        uint64 maxInterval;
    }

    /// @notice A posting, in order: the checkpoint's seq, the block time it was posted at and the signer epoch it was
    /// signed under. Postings' times and epochs never fall.
    struct Posting {
        uint64 seq;
        uint64 postedAt;
        uint64 epoch;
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
    /// @notice The most `maxInterval` may be: 16^5 commands, five rounds of a 16-way dissection.
    uint64 public constant MAX_INTERVAL = 1_048_576;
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
    /// @notice The most commands a checkpoint covers after its parent's, or from the log's first command for one with no
    /// parent.
    uint64 public immutable maxInterval;
    /// @notice The vault's holds, which the store reads the earliest held checkpoint from; zero when no challenge holds
    /// the vault's checkpoints.
    CheckpointHolds public immutable holds;

    /// @notice Whether a checkpoint has been posted.
    bool public hasCheckpoint;
    /// @notice The latest checkpoint's seq, zero before the first.
    uint64 public latestSeq;
    /// @notice When the latest checkpoint was posted, or, before the first, when the store was deployed,
    /// with the vault.
    uint64 public lastCheckpointAt;
    /// @notice The latest signer epoch whose strike paused withdrawals and claims, zero while none has: the pause
    /// holds until a checkpoint of a later epoch has passed its window (`strikePaused`).
    uint64 public strikePausedThrough;
    /// @dev Every posted checkpoint, by seq; empty, with no signer, for a seq never posted. A struck checkpoint's
    /// record stays until its seq is posted again, but no posting names it (`_valid`).
    mapping(uint64 seq => Stored) private records;
    /// @dev The postings of the checkpoints the vault holds, in order, at indices below `postingCount`, for the search
    /// for the latest past its window; a strike drops the struck ones from the end, and later postings take their
    /// places.
    mapping(uint256 index => Posting) private postings;
    uint256 private postingCount;
    /// @dev One past the index of the posting that recorded each seq's record.
    mapping(uint64 seq => uint256 index) private postingOf;
    /// @dev The rolling period's payments against young checkpoints, at `hour % CAP_BUCKETS`.
    Bucket[CAP_BUCKETS] private buckets;
    /// @dev The vault's dispute contracts.
    mapping(address account => bool) private disputeContracts;
    /// @notice Whether a dispute contract struck signer epoch `epoch`, or the strike of another epoch retired it, as the
    /// epoch in force: its key is not trusted again. The vault's schedule promotes past a struck epoch at once, and
    /// installs no standby key it vouched for.
    mapping(uint64 epoch => bool) public epochStruck;
    /// @notice Whether `key` was the signing key of a signer epoch that a strike marked (`epochStruck`). The vault's
    /// schedule installs no standby key with such a key in its vouch chain (`StandbyLineage.struck`).
    mapping(address key => bool) public keyStruck;
    /// @notice The vault's `currentRelease()` when checkpoint `seq` was posted, the release whose guest program a replay
    /// dispute judges it under, or zero where the registry refused the read with a reason; a struck checkpoint's stays
    /// until its seq is posted again, as its record does.
    mapping(uint64 seq => bytes32) public postedRelease;

    /// @notice Checkpoint `seq` committed `root`; `signature` is its ECDSA half.
    event CheckpointPosted(uint64 indexed seq, bytes32 root, bytes signature);
    /// @notice `disputeContract` became one of the vault's dispute contracts: at deployment, or added by the vault's
    /// timelock.
    event DisputeContractAdded(address indexed disputeContract);
    /// @notice Dispute contract `by` struck signer epoch `epoch`, whose signer was `signer`: the vault refuses
    /// checkpoint `firstSeq` and every checkpoint after it, `refused` in all, none when zero, and its latest checkpoint
    /// is `latestSeq` again, or none when `hasCheckpoint` is false. A nonzero `retired` is the signer of the epoch in
    /// force, which the strike retired, as the struck key or as a key whose history runs through a refused checkpoint;
    /// withdrawals and claims then pause until a checkpoint of a later epoch passes its window. Zero when the strike
    /// left the signer in force.
    event CheckpointsStruck(
        uint64 indexed epoch,
        address indexed by,
        address signer,
        uint64 firstSeq,
        uint64 refused,
        bool hasCheckpoint,
        uint64 latestSeq,
        address retired
    );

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
    /// @notice The checkpoint covers `interval` commands, more than `maxInterval`.
    error IntervalTooLong(uint64 interval, uint64 maxInterval);
    /// @notice The vault's current release could not be read at a posting, with no reason, as a read run out of gas
    /// fails.
    error ReleaseUnread();
    error InvalidMaxInterval(uint64 maxInterval);
    error InvalidCheckpointSigner();
    error InvalidPqSignature();
    error UnknownCheckpoint();
    error InvalidSignerEpoch();
    error NoSigner();
    error ExitNotDue(uint256 dueAt);
    error ZeroAddress();
    error NotGovernance();
    error NoCode(address account);
    error AlreadyDisputeContract(address account);
    error NotDisputeContract(address account);
    error UnknownEpoch(uint64 epoch);
    /// @notice A strike of signer epoch `through` pauses withdrawals and claims until a checkpoint of a later epoch has
    /// passed its window.
    error StrikePaused(uint64 through);
    /// @notice A challenge holds checkpoint `held`, at or before checkpoint `seq`, so nothing proven against `seq`
    /// pays until it resolves.
    error CheckpointHeld(uint64 seq, uint64 held);

    /// @param usdc_ The vault's USDC.
    /// @param terms The stamp tolerance, from a minute to 30 days: 15 minutes in production, and as long as its
    /// warps on a development chain whose clock a scenario moves days ahead; the challenge window, from a second
    /// to 12 hours; the cap's share, from one basis point to the whole; how long a checkpoint is young, longer
    /// than the window and at most 7 days; the holds; and the interval cap, from one command to `MAX_INTERVAL`.
    /// @param disputeContracts_ The vault's dispute contracts at deployment, none of them zero: deployed after the
    /// vault, at addresses their deployer predicts, so none need have code yet.
    constructor(IERC20 usdc_, Terms memory terms, address[] memory disputeContracts_) {
        if (terms.stampTolerance < MIN_STAMP_TOLERANCE || terms.stampTolerance > MAX_STAMP_TOLERANCE) {
            revert InvalidStampTolerance();
        }
        if (
            terms.challengeWindow < MIN_CHALLENGE_WINDOW || terms.challengeWindow > MAX_CHALLENGE_WINDOW
                || terms.youngCapBps == 0 || terms.youngCapBps > BPS || terms.youngFor <= terms.challengeWindow
                || terms.youngFor > MAX_YOUNG_FOR
        ) revert InvalidChallengeTerms();
        if (terms.maxInterval == 0 || terms.maxInterval > MAX_INTERVAL) revert InvalidMaxInterval(terms.maxInterval);
        vault = Vault(msg.sender);
        usdc = usdc_;
        stampTolerance = terms.stampTolerance;
        challengeWindow = terms.challengeWindow;
        youngCapBps = terms.youngCapBps;
        youngFor = terms.youngFor;
        holds = terms.holds;
        maxInterval = terms.maxInterval;
        deployedAt = uint64(block.timestamp);
        lastCheckpointAt = uint64(block.timestamp);
        for (uint256 i; i < disputeContracts_.length; ++i) {
            address account = disputeContracts_[i];
            if (account == address(0)) revert ZeroAddress();
            if (disputeContracts[account]) revert AlreadyDisputeContract(account);
            disputeContracts[account] = true;
            emit DisputeContractAdded(account);
        }
    }

    /// @notice Anyone may relay an enclave checkpoint. A successful receipt must precede withdrawal signing. The store
    /// records the vault's current release beside it (`postedRelease`).
    /// @param signature The signer's ECDSA signature over `checkpointDigest(checkpoint)`.
    /// @param pqSignature Its ML-DSA-65 signature over `engine.hybrid.v1 ‖ digest`, under the epoch's PQ key.
    /// @dev Reverts, checked in this order, once the vault's exit has started (`ExitActive`); unless the seq
    /// is above the latest and below the largest (`CheckpointNotExtended`) and the parent is exactly the latest,
    /// or none before the first (`CheckpointParentMismatch`); when it covers more than `maxInterval` commands, counted
    /// from the parent's seq or, with no parent, from seq zero inclusive (`IntervalTooLong`); unless `epoch` is the
    /// vault's signer epoch in force (`EpochNotCurrent`); unless the stamp lies within `stampTolerance` of the block's
    /// time either way, a checkpoint of exactly `maxInterval` commands only no later (`StampOutOfBounds`), and is no
    /// earlier than the parent's (`StampBeforeParent`); unless the ECDSA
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
        // A registry that refuses the read with a reason leaves the checkpoint no release rather than stopping
        // checkpoints; a read that fails with none, as one run out of gas does, reverts, so no relayer drops the release.
        try vault_.currentRelease() returns (bytes32 release) {
            postedRelease[checkpoint.seq] = release;
        } catch (bytes memory reason) {
            if (reason.length == 0) revert ReleaseUnread();
            // Not a struck checkpoint's release, at a seq posted again.
            delete postedRelease[checkpoint.seq];
        }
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

    /// @notice The latest checkpoint's root, zero while the vault holds none.
    function latestRoot() external view returns (bytes32) {
        return hasCheckpoint ? records[latestSeq].root : bytes32(0);
    }

    /// @notice Whether the vault holds checkpoint `seq`: posted, and not struck. Each view of a checkpoint below reads
    /// a struck one as never posted.
    function hasCheckpointAt(uint64 seq) external view returns (bool) {
        return _valid(seq);
    }

    /// @notice Checkpoint `seq`'s root, zero if the vault does not hold it.
    function checkpointRoots(uint64 seq) external view returns (bytes32) {
        return _held(seq).root;
    }

    /// @notice The signer that accepted checkpoint `seq`, unchanged by later rotations; zero if the vault does not
    /// hold it.
    function checkpointSignerAt(uint64 seq) external view returns (address) {
        return _held(seq).signer;
    }

    /// @notice The signer epoch checkpoint `seq` was signed under; zero if the vault does not hold it.
    function checkpointEpochAt(uint64 seq) external view returns (uint64) {
        return _held(seq).epoch;
    }

    /// @notice Everything checkpoint `seq` keeps, all zero if the vault does not hold it.
    function checkpointAt(uint64 seq) external view returns (Stored memory) {
        return _held(seq);
    }

    /// @notice The checkpoint that checkpoint `seq` named as its parent: the posting before its own among those the
    /// vault holds, with the command prefix it committed; `hasParent` false for the first the vault holds.
    /// @dev Reverts `UnknownCheckpoint` if the vault does not hold checkpoint `seq`.
    function parentOf(uint64 seq) external view returns (bool hasParent, uint64 parentSeq, bytes32 parentPrefix) {
        if (!_valid(seq)) revert UnknownCheckpoint();
        uint256 index = postingOf[seq] - 1;
        if (index == 0) return (false, 0, 0);
        parentSeq = postings[index - 1].seq;
        return (true, parentSeq, records[parentSeq].prefix);
    }

    /// @notice Whether `account` is one of the vault's dispute contracts, which strike here, and which `Staking` lets
    /// slash and the bond escrow lets post bonds, through the vault's `isDisputeContract`.
    function isDisputeContract(address account) external view returns (bool) {
        return disputeContracts[account];
    }

    /// @notice Whether the vault's schedule never promotes standby key `key`, which signer epoch `vouchedUnder` vouched
    /// for (`OperatorSchedule.promotable`): the vault installed it as a signer once, or a strike struck that epoch.
    function standbyExcluded(address key, uint64 vouchedUnder) external view returns (bool) {
        return epochStruck[vouchedUnder] || vault.wasSigner(key);
    }

    /// @notice Whether a strike's pause holds withdrawals and claims (`strikePausedThrough`).
    function strikePaused() external view returns (bool) {
        return _strikePaused();
    }

    /// @notice The root a claim proves against (`Vault.claimRoot`): checkpoint `seq`'s, once it is settled, while the
    /// signer epoch it was signed under is still the vault's and its signer not retired. No strike's pause holds then: a
    /// strike's pause names an epoch the vault has left, and a settled checkpoint of a later epoch lifts it.
    /// @dev Reverts, in this order, `UnknownCheckpoint` if the vault does not hold it, `InvalidSignerEpoch` once its
    /// epoch has ended, `NoSigner` while the signer is retired, `ChallengeWindowOpen` inside its window and
    /// `CheckpointHeld` while a challenge holds it or an earlier checkpoint: a refusal no wait ends before one that
    /// waiting does.
    function claimRoot(uint64 seq) external view returns (bytes32) {
        Stored storage record = _known(seq);
        _requireClaimable(record);
        _requireSettled(seq, record);
        return record.root;
    }

    /// @notice When the challenge window of checkpoint `seq` ends, from which a withdrawal or claim proven
    /// against it pays; zero if the vault does not hold it.
    function payableFrom(uint64 seq) external view returns (uint256) {
        return _valid(seq) ? uint256(records[seq].postedAt) + challengeWindow : 0;
    }

    /// @notice When checkpoint `seq` stops being young, from which the cap no longer counts payments against it;
    /// zero if the vault does not hold it.
    function uncappedFrom(uint64 seq) external view returns (uint256) {
        return _valid(seq) ? uint256(records[seq].postedAt) + youngFor : 0;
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
    /// @dev Reverts `NotVault` for any other caller, `UnknownCheckpoint` if the vault does not hold the checkpoint,
    /// `ChallengeWindowOpen` inside its window, `CheckpointHeld` while a challenge holds it or an earlier checkpoint,
    /// `StrikePaused` while a strike's pause holds, and `YoungCheckpointCapReached` past the cap (`_takeYoungCap`). The
    /// first payment once the pause has lifted clears it.
    function spend(uint64 seq, uint256 amount) external {
        if (msg.sender != address(vault)) revert NotVault();
        Stored storage record = _known(seq);
        _requireSettled(seq, record);
        uint64 through = strikePausedThrough;
        if (through != 0) {
            if (_strikePaused()) revert StrikePaused(through);
            strikePausedThrough = 0;
        }
        _takeYoungCap(seq, record, amount);
    }

    /// @notice Strikes signer epoch `epoch`. The calling dispute contract proved that the epoch's key signed what the
    /// log does not support, or that the epoch's challenged commands were not published. The vault rejects each of the
    /// epoch's checkpoints that is not settled, with every checkpoint after it. A checkpoint is not settled while it is
    /// inside its challenge window. It is also not settled while a challenge holds it or an earlier checkpoint. The
    /// vault's latest checkpoint moves back to the last checkpoint left. The epoch and its signing key are marked
    /// struck (`epochStruck`, `keyStruck`).
    /// A strike also reaches the current epoch in two cases. One is when the struck epoch's key is the vault's current
    /// signer's, as for the current epoch or one whose address the vault installed again. The other is when the strike
    /// rejected any checkpoint. The current epoch and its key are then marked struck too. The vault retires its signer
    /// unless it is retired already, and withdrawals and claims pause until a checkpoint of a later epoch is settled. A
    /// rejected checkpoint holds the signer in force too: its history runs through the rejected
    /// checkpoints, the last of which it went on from or signed, and signing their seqs again over the latest left would
    /// be an equivocation of its own. Another strike of an epoch already struck rejects what is left of it and changes
    /// nothing else.
    /// @return refused The checkpoints the strike rejected.
    /// @return paused Whether the strike retired the signer in force and paused.
    /// @dev Reverts `NotDisputeContract` for any other caller and `UnknownEpoch` for an epoch the vault has not begun.
    /// Every rejected checkpoint comes after the latest settled one, and so after any a payment proved against, so the
    /// latest moves back past none of those. Binary searches over the postings, so its cost does not grow with them.
    function strike(uint64 epoch) external returns (uint64 refused, bool paused) {
        if (!disputeContracts[msg.sender]) revert NotDisputeContract(msg.sender);
        Vault vault_ = vault;
        uint64 current = vault_.signerEpoch();
        if (epoch == 0 || epoch > current) revert UnknownEpoch(epoch);
        epochStruck[epoch] = true;
        uint256 count = postingCount;
        uint256 first = _firstStruck(epoch, count);
        uint64 firstSeq;
        if (first < count) {
            firstSeq = postings[first].seq;
            refused = uint64(count - first);
            postingCount = first;
            if (first == 0) {
                (hasCheckpoint, latestSeq, lastCheckpointAt) = (false, 0, deployedAt);
            } else {
                Posting memory last = postings[first - 1];
                (latestSeq, lastCheckpointAt) = (last.seq, last.postedAt);
            }
        }
        address signer = vault_.signerAtEpoch(epoch);
        keyStruck[signer] = true;
        address inForce = vault_.signerAtEpoch(current);
        paused = inForce == signer || refused != 0;
        if (paused) {
            epochStruck[current] = true;
            keyStruck[inForce] = true;
            if (current > strikePausedThrough) strikePausedThrough = current;
            vault_.retireSigner();
        }
        emit CheckpointsStruck(
            epoch, msg.sender, signer, firstSeq, refused, hasCheckpoint, latestSeq, paused ? inForce : address(0)
        );
    }

    /// @notice Adds `account`, a deployed contract, to the vault's dispute contracts: only the vault's timelock calls
    /// it, so an addition waits out its delay. Nothing removes one.
    /// @dev Reverts `NotGovernance` for any other caller, `NoCode` for an address with no code and
    /// `AlreadyDisputeContract` for one already named.
    function addDisputeContract(address account) external {
        if (msg.sender != address(vault.governance())) revert NotGovernance();
        if (account.code.length == 0) revert NoCode(account);
        if (disputeContracts[account]) revert AlreadyDisputeContract(account);
        disputeContracts[account] = true;
        emit DisputeContractAdded(account);
    }

    /// @notice The checkpoint an exit starting now takes, the latest settled one (`latestPastWindow`), once
    /// `exitPeriod` has passed since the posting of the latest checkpoint whose window has passed, held or not, or,
    /// while none has, since the store's deployment.
    /// @dev Reverts `ExitNotDue` naming when that is.
    function exitCheckpoint(uint64 exitPeriod) external view returns (bool found, uint64 seq, bytes32 root) {
        uint256 dueAt = exitDueAt(exitPeriod);
        if (block.timestamp < dueAt) revert ExitNotDue(dueAt);
        (found, seq, root,) = latestPastWindow();
    }

    /// @notice When an exit comes due: `exitPeriod` after the posting of the latest checkpoint whose window has passed,
    /// held or not, or, while none has, after the store's deployment.
    function exitDueAt(uint64 exitPeriod) public view returns (uint256) {
        (bool past, uint256 index) = _lastPastWindow();
        return uint256(past ? postings[index].postedAt : deployedAt) + exitPeriod;
    }

    /// @notice The latest settled checkpoint, which the exit takes: its challenge window has passed and no challenge
    /// holds it or an earlier checkpoint. `since` is its posting time; none before one is, with `since` the store's
    /// deployment.
    function latestPastWindow() public view returns (bool found, uint64 seq, bytes32 root, uint64 since) {
        (bool past, uint256 index) = _lastSettled();
        if (past) {
            Posting memory posting = postings[index];
            return (true, posting.seq, records[posting.seq].root, posting.postedAt);
        }
        return (false, 0, 0, deployedAt);
    }

    /// @dev The record of checkpoint `seq`, reverting `UnknownCheckpoint` if the vault does not hold it.
    function _known(uint64 seq) private view returns (Stored storage record) {
        if (!_valid(seq)) revert UnknownCheckpoint();
        record = records[seq];
    }

    /// @dev Whether the vault holds checkpoint `seq`: the posting that recorded it is still among the vault's postings,
    /// not struck and not taken by a later one.
    function _valid(uint64 seq) private view returns (bool) {
        uint256 index = postingOf[seq];
        return index != 0 && index <= postingCount && postings[index - 1].seq == seq;
    }

    /// @dev Checkpoint `seq`'s record while the vault holds it, an empty one otherwise.
    function _held(uint64 seq) private view returns (Stored memory record) {
        if (_valid(seq)) record = records[seq];
    }

    /// @dev Whether a strike's pause holds: one struck the epoch `strikePausedThrough` names, and no checkpoint of a
    /// later epoch is settled since. Postings' epochs never fall, so the latest settled decides.
    function _strikePaused() private view returns (bool) {
        uint64 through = strikePausedThrough;
        if (through == 0) return false;
        (bool settled, uint256 index) = _lastSettled();
        return !settled || postings[index].epoch <= through;
    }

    /// @dev The index of the latest posting whose challenge window has passed, if any.
    function _lastPastWindow() private view returns (bool found, uint256 index) {
        if (block.timestamp >= challengeWindow) {
            (found, index) = _lastBelow(block.timestamp - challengeWindow + 1, false);
        }
    }

    /// @dev The index of the latest settled posting, if any: the latest past its window whose seq is below the earliest
    /// held one (`_heldFrom`). Postings' seqs rise, so it is the earlier of the latest past its window and the latest
    /// below that seq.
    function _lastSettled() private view returns (bool found, uint256 index) {
        (found, index) = _lastPastWindow();
        uint256 heldFrom = _heldFrom();
        if (found && postings[index].seq >= heldFrom) (found, index) = _lastBelow(heldFrom, true);
    }

    /// @dev The index of the first of the `count` postings a strike of `epoch` refuses, `count` when it refuses none:
    /// the epoch's first that is not settled. Postings' epochs never fall, and those not settled are those after the
    /// latest settled, so the first of them of `epoch` or a later epoch is the epoch's first not settled, or none of the
    /// epoch's is.
    function _firstStruck(uint64 epoch, uint256 count) private view returns (uint256) {
        (bool settled, uint256 low) = _lastSettled();
        if (settled) ++low;
        uint256 high = count;
        while (low < high) {
            uint256 middle = (low + high) / 2;
            if (postings[middle].epoch < epoch) low = middle + 1;
            else high = middle;
        }
        return low < count && postings[low].epoch == epoch ? low : count;
    }

    /// @dev Reverts `InvalidSignerEpoch` once the signer epoch of the checkpoint of record `record` has ended, and
    /// `NoSigner` while the guardian has retired the signer.
    function _requireClaimable(Stored storage record) private view {
        if (record.epoch != vault.signerEpoch()) revert InvalidSignerEpoch();
        if (vault.checkpointSigner() == address(0)) revert NoSigner();
    }

    /// @dev The earliest held checkpoint's seq, past every seq when the vault names no holds or none is held.
    function _heldFrom() private view returns (uint256) {
        CheckpointHolds holds_ = holds;
        if (address(holds_) == address(0)) return type(uint256).max;
        (bool held, uint64 first) = holds_.firstHeld();
        return held ? first : type(uint256).max;
    }

    /// @dev Reverts `ChallengeWindowOpen` while checkpoint `seq`, of record `record`, is inside its window, and
    /// `CheckpointHeld` while a challenge holds it or an earlier checkpoint.
    function _requireSettled(uint64 seq, Stored storage record) private view {
        uint256 payableFrom_ = uint256(record.postedAt) + challengeWindow;
        if (block.timestamp < payableFrom_) revert ChallengeWindowOpen(seq, payableFrom_);
        uint256 heldFrom = _heldFrom();
        if (seq >= heldFrom) revert CheckpointHeld(seq, uint64(heldFrom));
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

    /// @dev The index of the latest posting whose posting time, or with `bySeq` whose seq, is below `bound`, if any:
    /// both rise with the index. A doubling search back from the latest, then a binary search, so it reads a few
    /// postings when the latest are below and logarithmically many however many are not.
    function _lastBelow(uint256 bound, bool bySeq) private view returns (bool found, uint256 index) {
        // Every posting from `high` on is at or past `bound`.
        uint256 high = postingCount;
        uint256 step = 1;
        while (high > 0) {
            uint256 low = high > step ? high - step : 0;
            if (_below(postings[low], bound, bySeq)) {
                while (high - low > 1) {
                    uint256 middle = (low + high) / 2;
                    if (_below(postings[middle], bound, bySeq)) low = middle;
                    else high = middle;
                }
                return (true, low);
            }
            (high, step) = (low, step * 2);
        }
    }

    /// @dev Whether `posting`'s posting time, or with `bySeq` its seq, is below `bound`.
    function _below(Posting storage posting, uint256 bound, bool bySeq) private view returns (bool) {
        return (bySeq ? posting.seq : posting.postedAt) < bound;
    }

    /// @dev Reverts unless `checkpoint` may extend the latest, as `postCheckpoint` states, but for its
    /// signatures.
    function _requireExtends(Vault vault_, Checkpoint calldata checkpoint) private view {
        if (vault_.exitStartedAt() != 0) revert ExitActive();
        bool posted = hasCheckpoint;
        uint64 latest = latestSeq;
        Stored storage parent = records[latest];
        // The largest seq is refused: no checkpoint could extend it, and no hold could name it.
        if (checkpoint.seq == type(uint64).max || (posted && checkpoint.seq <= latest)) revert CheckpointNotExtended();
        // With none held, a struck record may sit at seq 0: the first checkpoint names no root.
        bytes32 parentRoot = posted ? parent.root : bytes32(0);
        if (checkpoint.hasParent != posted || checkpoint.parentSeq != latest || checkpoint.parentRoot != parentRoot) {
            revert CheckpointParentMismatch();
        }
        // The seq is below the largest, so the first checkpoint's count does not overflow.
        uint64 interval = posted ? checkpoint.seq - latest : checkpoint.seq + 1;
        if (interval > maxInterval) revert IntervalTooLong(interval, maxInterval);
        uint64 epoch = vault_.signerEpoch();
        if (checkpoint.epoch != epoch) revert EpochNotCurrent(checkpoint.epoch, epoch);
        uint256 nowMs = block.timestamp * 1000;
        uint256 toleranceMs = uint256(stampTolerance) * 1000;
        // A full interval's link of a chain posted after a delay may be older than the bound.
        bool stale = uint256(checkpoint.stamp) + toleranceMs < nowMs && interval != maxInterval;
        if (stale || checkpoint.stamp > nowMs + toleranceMs) {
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
        uint256 index = postingCount;
        postings[index] = Posting(checkpoint.seq, uint64(block.timestamp), checkpoint.epoch);
        postingOf[checkpoint.seq] = index + 1;
        postingCount = index + 1;
    }
}
