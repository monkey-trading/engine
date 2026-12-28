// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";

import {BondEscrow} from "./BondEscrow.sol";
import {CheckpointHolds} from "./CheckpointHolds.sol";
import {CheckpointStore} from "./CheckpointStore.sol";
import {LogHeads} from "./LogHeads.sol";
import {OperatorRegistry} from "./OperatorRegistry.sol";
import {OperatorSchedule} from "./OperatorSchedule.sol";
import {Staking} from "./Staking.sol";
import {Vault} from "./Vault.sol";

/// @title Availability
/// @notice Challenges of the vault's checkpoints whose commands a challenger cannot get. Anyone may bond a challenge
/// naming a checkpoint the vault holds inside its challenge window and one range of its commands: the commands between
/// two neighbouring prefix points, which the checkpoint's points root commits (`engine.checkpoint.points.v1`). The
/// challenge holds the checkpoint and every later one (`CheckpointHolds`) until it resolves. One challenge of a
/// checkpoint's range is open at a time, and a range once published is never challenged again.
/// @notice The bond is the availability bond in force, read from the bond escrow, which raises it after each lost
/// challenge and lowers it back over time; this contract keeps no counter of its own.
/// @notice Anyone answers a challenge by publishing the range on chain: first its two endpoint points with their paths
/// against the points root, beside the paths of the root's first point, the parent checkpoint's, and its last, the
/// checkpoint's own seq and prefix (`bound`), so no tree but the checkpoint's own answers; an index past the last range
/// names the last range. Then come the command entries between the endpoints (`publish`), each as the canonical bytes
/// the command digest hashes, in as many transactions as it takes. Each publisher builds its own publication, so one
/// that sends other bytes stops no other. The contract rehashes each entry with the SHA-256 precompile, in 64 KiB
/// chunks for a command sealed in the v2 format (`engine.log.command.v2`) or whole for an older one
/// (`engine.log.command.v1`), extends the command prefix from the range's first point
/// (`engine.log.command-prefix.v1`), and keeps the prefix and the open entry's hash between transactions. The
/// publication ends with the range's last command: it stands when the prefix there equals the committed one, and
/// otherwise it is discarded and its publisher may start again.
/// @notice Each entry's framing is checked as it is published: it must open as the command at its seq,
/// `{"seq":<seq>,"ts":`, and close its object with `}`. This is the whole of the check the contract makes of an entry's
/// form; a full parse is left to whoever replays the published range.
/// @notice A standing, well-framed publication before the deadline wins the challenge: the hold ends, the range is
/// recorded as published, and the forfeited bond pays the publisher's gas at `gasRate` per byte of its calls' encodings,
/// with the rest to the member the checkpoint names, or to the publisher when it names none. A challenge whose index,
/// past the last range, names a range published already or named by another open challenge is lost the same way, the
/// bounding call paid as a publication. A publication that stands but has an
/// entry whose framing fails, or no standing publication by the deadline, strikes the checkpoint's signer epoch
/// through the vault's checkpoint store, which refuses the epoch's checkpoints that are not settled, the held one and
/// every later one among them; the challenger's bond is returned, the member the checkpoint names loses its whole
/// self-bond to the challenger, and, while the strike paused the vault, the schedule is asked to promote at once.
/// @notice A challenge whose checkpoint the vault no longer holds, because another dispute struck it, is closed by
/// anyone, its hold released and its bond returned; an answer or a strike that comes first closes it the same way.
/// @dev No admin and no upgrade. The vault must name this contract among its dispute contracts, and its store must
/// name the vault's holds. The published bytes live in the publication transactions' calldata, which
/// `PiecesPublished` locates; the contract keeps only their hashes.
contract Availability {
    using SafeERC20 for IERC20;

    /// @notice A challenge's state.
    enum Status {
        None,
        Open,
        Published,
        Answered,
        Struck,
        Closed
    }

    /// @notice A prefix point: a seq and the cumulative command prefix after it, or, at seq zero with a zero prefix,
    /// the prefix before any command.
    struct Point {
        uint64 seq;
        bytes32 prefix;
    }

    /// @notice What proves a challenge's range against its checkpoint's points root: `count` and `tree`, the root's
    /// preimage; the points that bound the range, each with its path of siblings from the leaf up; and the paths of the
    /// tree's first point, the parent's, and its last, the checkpoint's own, which the contract knows.
    struct Bounds {
        uint64 count;
        bytes32 tree;
        Point start;
        bytes32[] startPath;
        Point end;
        bytes32[] endPath;
        bytes32[] firstPath;
        bytes32[] lastPath;
    }

    /// @notice A challenge: who bonded it, the checkpoint at `seq` it names, as posted at `postedAt` under signer epoch
    /// `epoch` with turn assignment `turn` and `position`, and the range of the checkpoint's points it names, from
    /// point `index` to point `index + 1`. Once bounded, the range runs from the command at `firstSeq` to the one at
    /// `endSeq`, the prefix before it `startPrefix` and after it `endPrefix`.
    struct Challenge {
        address challenger;
        uint64 seq;
        uint32 index;
        uint64 dueAt;
        uint64 postedAt;
        uint64 epoch;
        uint16 position;
        Status status;
        bool bounded;
        uint64 turn;
        uint64 firstSeq;
        uint64 endSeq;
        uint256 bond;
        bytes32 points;
        bytes32 startPrefix;
        bytes32 endPrefix;
    }

    /// @notice One publisher's publication of a challenge's range: the prefix after its last whole entry, the open
    /// entry's chained hash and the chunks of it taken (zero when none is open), the seq of the entry it publishes
    /// next, whether an entry's framing failed, and the bytes its calls' canonical encodings take.
    struct Track {
        bytes32 prefix;
        bytes32 entry;
        uint64 nextSeq;
        uint32 chunks;
        bool malformed;
        bool started;
        uint256 calldataBytes;
    }

    /// @notice The bytes of a v2 command's canonical encoding each SHA-256 call of its digest takes: 64 KiB.
    uint256 public constant CHUNK = 65_536;
    /// @notice The gas a strike that paused the vault keeps for the promotion it asks for, as `FaultProof` keeps: the
    /// schedule's scan of a turn's positions at the member limit, about 4.4M gas with every member read in full before
    /// the one it promotes, with room to spare, so a caller's gas estimate cannot let the strike land with its
    /// promotion starved.
    uint256 public constant PROMOTION_GAS = 6_000_000;
    /// @notice The bounds on the deadline, in seconds.
    uint64 public constant MIN_DEADLINE = 1 minutes;
    uint64 public constant MAX_DEADLINE = 7 days;

    uint8 private constant ENDS = 0x01;
    uint8 private constant WHOLE = 0x02;
    /// @dev The bytes a `publish` call's encoding takes beside its pieces, which it pads to a whole word: the selector,
    /// the id, and the pieces' offset and length.
    uint256 private constant CALL_BYTES = 100;
    /// @dev The bytes a `bound` call's encoding takes beside its paths' siblings: the selector, the id, the bounds'
    /// offset, the bounds' ten head words and its four paths' lengths.
    uint256 private constant BOUND_BYTES = 516;

    /// @notice The vault whose checkpoints are challenged.
    Vault public immutable vault;
    /// @notice The vault's checkpoint store.
    CheckpointStore public immutable store;
    /// @notice The vault's holds.
    CheckpointHolds public immutable holds;
    /// @notice The escrow that holds the bonds.
    BondEscrow public immutable escrow;
    /// @notice The bonds' token: the vault's USDC.
    IERC20 public immutable usdc;
    /// @notice Seconds from a challenge's opening by which its range must be published.
    uint64 public immutable deadline;
    /// @notice USDC base units a lost bond pays its publisher per byte of its publication's calls, each counted as its
    /// canonical encoding.
    uint256 public immutable gasRate;

    /// @notice The challenges opened so far; ids run from 1.
    uint256 public challengeCount;
    mapping(uint256 id => Challenge) private challenges;
    mapping(uint256 id => mapping(address publisher => Track)) private tracks;
    /// @notice The open challenge of each subject (`subjectOf`), zero for none.
    mapping(bytes32 subject => uint256 id) public openChallenge;
    /// @notice Whether each subject's range has been published.
    mapping(bytes32 subject => bool) public published;

    /// @notice `challenger` bonded challenge `id` of checkpoint `seq`'s range `index`, posting `bond` USDC base units as
    /// escrow bond `bondId`; its range must be published before `dueAt`.
    event Challenged(
        uint256 indexed id,
        uint64 indexed seq,
        uint32 index,
        address indexed challenger,
        uint256 bondId,
        uint256 bond,
        uint64 dueAt
    );
    /// @notice Challenge `id`'s range, from point `index`, runs from the command at `firstSeq`, after prefix
    /// `startPrefix`, to the command at `endSeq`, after which the prefix is `endPrefix`.
    event RangeBounded(
        uint256 indexed id, uint32 index, uint64 firstSeq, bytes32 startPrefix, uint64 endSeq, bytes32 endPrefix
    );
    /// @notice A call from `publisher` carried pieces of challenge `id`'s range, its first piece taking chunk `chunk` of
    /// the entry at `seq`: the call's input holds them.
    event PiecesPublished(uint256 indexed id, address indexed publisher, uint64 seq, uint32 chunk);
    /// @notice `publisher`'s publication of challenge `id`'s range ended on a prefix other than the committed one and
    /// was discarded.
    event PublicationDiscarded(uint256 indexed id, address indexed publisher);
    /// @notice `publisher` published challenge `id`'s range, or, with `published` false, proved it names none; the
    /// forfeited bond paid `gas` to the publisher and `rest` to `winner`.
    event ChallengeLost(
        uint256 indexed id, address indexed publisher, bool published, uint256 gas, address winner, uint256 rest
    );
    /// @notice Challenge `id` struck signer epoch `epoch`, the published range's framing failed when `malformed` and
    /// its deadline passed otherwise; `member`, the member the checkpoint names, zero for none, lost `slashed` of its
    /// self-bond to the challenger.
    event ChallengeWon(uint256 indexed id, uint64 indexed epoch, bool malformed, address member, uint256 slashed);
    /// @notice Challenge `id` was closed, its checkpoint no longer held by the vault, and its bond returned.
    event ChallengeClosed(uint256 indexed id);

    error InvalidDeadline(uint64 deadline);
    error WrongVault();
    error NoHolds();
    /// @notice The vault does not hold checkpoint `seq` inside its challenge window.
    error NotChallengeable(uint64 seq);
    error RangePublished(uint64 seq, uint32 index);
    error AlreadyChallenged(uint256 id);
    error NotOpen(uint256 id);
    error DeadlinePassed(uint256 id, uint64 dueAt);
    error DeadlineNotPassed(uint256 id, uint64 dueAt);
    error AlreadyBounded(uint256 id);
    error NotBounded(uint256 id);
    error PointsMismatch(uint256 id);
    error InvalidPath(uint256 id);
    error InvalidPieces(uint256 id, uint256 offset);
    error StillHeld(uint256 id);
    /// @notice The named member's self-bond slash in challenge `id` failed with no reason, as one run out of gas does.
    error BondSlashFailed(uint256 id, address member);
    /// @notice A strike that paused the vault had less than `PROMOTION_GAS` left for its promotion.
    error PromotionGasShort(uint256 left);

    /// @param vault_ The vault, already deployed, whose store names its holds.
    /// @param escrow_ The bond escrow over that vault.
    /// @param deadline_ Seconds from a challenge's opening by which its range must be published.
    /// @param gasRate_ USDC base units a lost bond pays its publisher per byte of its publication's calls.
    constructor(Vault vault_, BondEscrow escrow_, uint64 deadline_, uint256 gasRate_) {
        if (deadline_ < MIN_DEADLINE || deadline_ > MAX_DEADLINE) revert InvalidDeadline(deadline_);
        if (escrow_.vault() != address(vault_) || escrow_.usdc() != vault_.usdc()) revert WrongVault();
        CheckpointStore store_ = vault_.checkpointStore();
        CheckpointHolds holds_ = store_.holds();
        if (address(holds_) == address(0)) revert NoHolds();
        vault = vault_;
        store = store_;
        holds = holds_;
        escrow = escrow_;
        usdc = escrow_.usdc();
        deadline = deadline_;
        gasRate = gasRate_;
    }

    /// @notice Bonds a challenge of checkpoint `seq`'s range from point `index` to point `index + 1`, holding the
    /// checkpoint and every later one until it resolves. The caller pays the availability bond in force, approving this
    /// contract for it first, and is paid back on a win.
    /// @return id The challenge's id.
    /// @dev Reverts `NotChallengeable` unless the vault holds the checkpoint inside its window, `RangePublished` once the
    /// range has been published, and `AlreadyChallenged` while a challenge of it is open.
    /// A hold is kept by seq (`CheckpointHolds`), so an open challenge of a struck posting delays the settlement of one
    /// posted again at its seq until anyone calls `close`, which costs liveness only.
    function challenge(uint64 seq, uint32 index) external returns (uint256 id) {
        CheckpointStore.Stored memory record = store.checkpointAt(seq);
        if (record.signer == address(0) || store.payableFrom(seq) <= block.timestamp) revert NotChallengeable(seq);
        bytes32 subject = subjectOf(seq, record.epoch, record.postedAt, record.points, index);
        if (published[subject]) revert RangePublished(seq, index);
        uint256 open = openChallenge[subject];
        if (open != 0) revert AlreadyChallenged(open);
        id = ++challengeCount;
        openChallenge[subject] = id;
        Challenge storage c = challenges[id];
        (c.challenger, c.seq, c.index, c.status) = (msg.sender, seq, index, Status.Open);
        (c.dueAt, c.postedAt, c.epoch) = (uint64(block.timestamp) + deadline, record.postedAt, record.epoch);
        (c.turn, c.position, c.points) = (record.turn, record.position, record.points);
        uint256 amount = escrow.bondOf(BondEscrow.Kind.Availability);
        usdc.safeTransferFrom(msg.sender, address(this), amount);
        usdc.forceApprove(address(escrow), amount);
        (uint256 bondId,) = escrow.post(BondEscrow.Kind.Availability, msg.sender);
        c.bond = bondId;
        holds.hold(seq);
        emit Challenged(id, seq, index, msg.sender, bondId, amount, c.dueAt);
    }

    /// @notice Proves challenge `id`'s range against its checkpoint's points root (`Bounds`): the count and tree hash to
    /// the root, the tree's first point is the parent's, `(0, 0)` with none, and its last is the checkpoint's own seq and
    /// prefix. An index past the last range names the last range, and the challenge moves to it; when that range is
    /// published already, or another open challenge names it, the challenge is lost at once instead, the caller its
    /// publisher. A checkpoint the vault no longer holds closes the challenge (`close`). Anyone may call it, before the
    /// deadline, once.
    /// @dev Reverts `NotOpen` unless the challenge is open, `DeadlinePassed` past its deadline, `AlreadyBounded` once
    /// bounded, `PointsMismatch` unless the count is at least two and it and the tree hash to the points root, and
    /// `InvalidPath` unless all four paths lead to the tree.
    function bound(uint256 id, Bounds calldata bounds) external {
        Challenge storage c = _open(id);
        if (c.bounded) revert AlreadyBounded(id);
        CheckpointStore.Stored memory record = store.checkpointAt(c.seq);
        if (!_same(c, record)) {
            _close(id, c);
            return;
        }
        uint32 index = _rangeOf(id, c, bounds, record.prefix);
        if (index != c.index && !_move(id, c, index)) {
            uint256 siblings =
                bounds.startPath.length + bounds.endPath.length + bounds.firstPath.length + bounds.lastPath.length;
            _lose(id, c, msg.sender, BOUND_BYTES + 32 * siblings, false);
            return;
        }
        Point calldata start = bounds.start;
        uint64 firstSeq = start.seq == 0 && start.prefix == 0 ? 0 : start.seq + 1;
        uint64 endSeq = bounds.end.seq;
        bytes32 endPrefix = bounds.end.prefix;
        c.firstSeq = firstSeq;
        c.endSeq = endSeq;
        c.startPrefix = start.prefix;
        c.endPrefix = endPrefix;
        c.bounded = true;
        emit RangeBounded(id, index, firstSeq, start.prefix, endSeq, endPrefix);
    }

    /// @notice Publishes pieces of challenge `id`'s range on the caller's own publication, continuing where its last
    /// call stopped. `pieces` is a run of pieces, each a flags byte, a three-byte big-endian length and that many bytes:
    /// flag `0x01` ends the entry, and flag `0x02` marks an entry hashed whole, which takes a single piece. A v2 entry's
    /// pieces are its 64 KiB chunks in order, each but the last exactly `CHUNK` bytes. The entry at the range's last seq
    /// ends the publication, which then stands or is discarded, and no piece may follow it.
    /// @dev Reverts `NotOpen` unless the challenge is open, `DeadlinePassed` past its deadline, `NotBounded` before
    /// `bound`, and `InvalidPieces`, naming the offset, for a call with no pieces and a piece that overruns `pieces`, is
    /// empty, carries another flag, is whole but not an entry's only piece, is a v2 chunk of the wrong length, or
    /// follows the range's end. A standing publication with a badly framed entry strikes, and reverts `BondSlashFailed`
    /// or `PromotionGasShort` as `strike` does.
    function publish(uint256 id, bytes calldata pieces) external {
        Challenge storage c = _open(id);
        if (!c.bounded) revert NotBounded(id);
        if (pieces.length == 0) revert InvalidPieces(id, 0);
        Track memory t = tracks[id][msg.sender];
        if (!t.started) {
            t.started = true;
            (t.prefix, t.nextSeq) = (c.startPrefix, c.firstSeq);
        }
        emit PiecesPublished(id, msg.sender, t.nextSeq, t.chunks);
        t.calldataBytes += CALL_BYTES + (pieces.length + 31) / 32 * 32;
        uint64 endSeq = c.endSeq;
        uint256 offset;
        while (offset < pieces.length) {
            if (t.nextSeq > endSeq || pieces.length - offset < 4) revert InvalidPieces(id, offset);
            uint8 flags = uint8(pieces[offset]);
            uint256 length = uint24(bytes3(pieces[offset + 1:offset + 4]));
            if (length == 0 || flags > (ENDS | WHOLE) || pieces.length - offset - 4 < length) {
                revert InvalidPieces(id, offset);
            }
            bytes calldata data = pieces[offset + 4:offset + 4 + length];
            bool ends = flags & ENDS != 0;
            bool whole = flags & WHOLE != 0;
            if (whole && (!ends || t.chunks != 0)) revert InvalidPieces(id, offset);
            if (!whole && (length > CHUNK || (!ends && length != CHUNK))) revert InvalidPieces(id, offset);
            offset += 4 + length;
            if (t.chunks == 0) {
                if (!_opens(data, t.nextSeq)) t.malformed = true;
                t.entry = _sha256(whole ? bytes32("engine.log.command.v1") : bytes32("engine.log.command.v2"), 21, data);
            } else {
                t.entry = _sha256(t.entry, 32, data);
            }
            if (!ends) {
                ++t.chunks;
                continue;
            }
            if (data[length - 1] != "}") t.malformed = true;
            t.prefix = _extend(t.prefix, t.entry);
            (t.entry, t.chunks) = (0, 0);
            if (t.nextSeq < endSeq) {
                ++t.nextSeq;
                continue;
            }
            if (offset != pieces.length) revert InvalidPieces(id, offset);
            if (t.prefix != c.endPrefix) {
                delete tracks[id][msg.sender];
                emit PublicationDiscarded(id, msg.sender);
                return;
            }
            if (t.malformed) _win(id, c, true);
            else _lose(id, c, msg.sender, t.calldataBytes, true);
            return;
        }
        tracks[id][msg.sender] = t;
    }

    /// @notice Strikes challenge `id`'s checkpoint once its deadline has passed with no standing publication. Anyone
    /// may call it. A checkpoint the vault no longer holds is closed instead (`close`).
    /// @dev Reverts `NotOpen` unless the challenge is open, `DeadlineNotPassed` before its deadline, `BondSlashFailed`
    /// when the slash of the named member's self-bond fails with no reason, and `PromotionGasShort` when the strike
    /// paused the vault with less than `PROMOTION_GAS` left.
    function strike(uint256 id) external {
        Challenge storage c = challenges[id];
        if (c.status != Status.Open) revert NotOpen(id);
        if (block.timestamp < c.dueAt) revert DeadlineNotPassed(id, c.dueAt);
        _win(id, c, false);
    }

    /// @notice Closes challenge `id`, whose checkpoint the vault no longer holds as it was challenged, another dispute
    /// having struck it: its hold is released and its bond returned. Anyone may call it.
    /// @dev Reverts `NotOpen` unless the challenge is open, and `StillHeld` while the vault holds the checkpoint.
    function close(uint256 id) external {
        Challenge storage c = challenges[id];
        if (c.status != Status.Open) revert NotOpen(id);
        if (_standing(c)) revert StillHeld(id);
        _close(id, c);
    }

    /// @notice Challenge `id`.
    function challengeOf(uint256 id) external view returns (Challenge memory) {
        return challenges[id];
    }

    /// @notice `publisher`'s publication of challenge `id`'s range so far.
    function trackOf(uint256 id, address publisher) external view returns (Track memory) {
        return tracks[id][publisher];
    }

    /// @notice A challenge's subject: the posting of checkpoint `seq` under signer epoch `epoch` at `postedAt`, with
    /// points root `points`, and the range from point `index`. A checkpoint posted again at the same seq is another
    /// posting, so a challenge of a struck one never stands in the way of the new one's.
    function subjectOf(uint64 seq, uint64 epoch, uint64 postedAt, bytes32 points, uint32 index)
        public
        pure
        returns (bytes32)
    {
        return keccak256(abi.encode(seq, epoch, postedAt, points, index));
    }

    /// @dev The subject of range `index` of the posting challenge `c` names.
    function _subject(Challenge storage c, uint32 index) private view returns (bytes32) {
        return subjectOf(c.seq, c.epoch, c.postedAt, c.points, index);
    }

    /// @dev Challenge `id`, reverting unless it is open and its deadline has not passed.
    function _open(uint256 id) private view returns (Challenge storage c) {
        c = challenges[id];
        if (c.status != Status.Open) revert NotOpen(id);
        if (block.timestamp >= c.dueAt) revert DeadlinePassed(id, c.dueAt);
    }

    /// @dev Ends challenge `id` lost: its range published by `publisher`, or, unless `range`, published already or named
    /// by another open challenge. The hold ends, and the forfeited bond pays `publisher` `calldataBytes` at `gasRate`,
    /// the rest to the member the checkpoint names or, naming none, to `publisher`. A checkpoint the vault no longer
    /// holds is closed instead.
    function _lose(uint256 id, Challenge storage c, address publisher, uint256 calldataBytes, bool range) private {
        if (!_standing(c)) {
            _close(id, c);
            return;
        }
        bytes32 subject = _subject(c, c.index);
        c.status = range ? Status.Published : Status.Answered;
        delete openChallenge[subject];
        if (range) published[subject] = true;
        holds.release(c.seq);
        uint256 bondId = c.bond;
        uint256 forfeited = escrow.settle(bondId, BondEscrow.Outcome.Lost);
        uint256 rate = gasRate;
        uint256 gas = rate == 0 || calldataBytes <= forfeited / rate ? calldataBytes * rate : forfeited;
        if (gas != 0) escrow.pay(bondId, publisher, gas);
        uint256 rest = forfeited - gas;
        address winner = _named(c);
        if (winner == address(0)) winner = publisher;
        if (rest != 0) escrow.pay(bondId, winner, rest);
        emit ChallengeLost(id, publisher, range, gas, winner, rest);
    }

    /// @dev Ends challenge `id` won, its range published with a failed framing when `malformed` and unpublished by its
    /// deadline otherwise: the checkpoint's signer epoch is struck while the hold still keeps the checkpoint unsettled,
    /// the hold ends, the bond returns to the challenger and the named member's self-bond goes to it. A checkpoint the
    /// vault no longer holds is closed instead.
    function _win(uint256 id, Challenge storage c, bool malformed) private {
        if (!_standing(c)) {
            _close(id, c);
            return;
        }
        c.status = Status.Struck;
        delete openChallenge[_subject(c, c.index)];
        (, bool paused) = store.strike(c.epoch);
        holds.release(c.seq);
        escrow.settle(c.bond, BondEscrow.Outcome.Won);
        address member = _named(c);
        uint256 slashed;
        if (member != address(0)) {
            Staking staking = vault.registry().staking();
            try staking.slashBond(member, type(uint256).max, c.challenger) returns (uint256 taken) {
                slashed = taken;
            } catch (bytes memory reason) {
                // A refusal names its reason; a call that failed with none, as one run out of gas does, would let the
                // caller spare the member's self-bond.
                if (reason.length == 0) revert BondSlashFailed(id, member);
            }
        }
        emit ChallengeWon(id, c.epoch, malformed, member, slashed);
        if (paused) {
            if (gasleft() < PROMOTION_GAS) revert PromotionGasShort(gasleft());
            _promote();
        }
    }

    /// @dev Closes challenge `id` with its bond returned.
    function _close(uint256 id, Challenge storage c) private {
        c.status = Status.Closed;
        delete openChallenge[_subject(c, c.index)];
        holds.release(c.seq);
        escrow.settle(c.bond, BondEscrow.Outcome.Won);
        emit ChallengeClosed(id);
    }

    /// @dev Whether the vault still holds the checkpoint `c` challenged, as it was posted: one posted again at its seq
    /// is another.
    function _standing(Challenge storage c) private view returns (bool) {
        return _same(c, store.checkpointAt(c.seq));
    }

    /// @dev Whether `record`, the vault's record at `c`'s seq, is the checkpoint `c` challenged: one posted under another
    /// signer epoch, or at another time or points, is another.
    function _same(Challenge storage c, CheckpointStore.Stored memory record) private view returns (bool) {
        return record.signer != address(0) && record.epoch == c.epoch && record.postedAt == c.postedAt
            && record.points == c.points;
    }

    /// @dev The range `bounds` proves for challenge `id`: from its index, or from the last range's when its index is
    /// past it. The tree's first point must be the parent's and its last the checkpoint's own, after which the prefix
    /// is `prefix`.
    function _rangeOf(uint256 id, Challenge storage c, Bounds calldata bounds, bytes32 prefix)
        private
        view
        returns (uint32 index)
    {
        uint64 count = bounds.count;
        if (
            count < 2 || count - 1 > type(uint32).max
                || keccak256(abi.encodePacked("engine.checkpoint.points.v1", count, bounds.tree)) != c.points
        ) revert PointsMismatch(id);
        uint256 depth;
        while ((uint256(1) << depth) < count) ++depth;
        (, uint64 parentSeq, bytes32 parentPrefix) = store.parentOf(c.seq);
        index = c.index < count - 1 ? c.index : uint32(count - 2);
        if (
            !_proves(bounds.tree, 0, Point(parentSeq, parentPrefix), bounds.firstPath, depth)
                || !_proves(bounds.tree, count - 1, Point(c.seq, prefix), bounds.lastPath, depth)
                || !_proves(bounds.tree, index, bounds.start, bounds.startPath, depth)
                || !_proves(bounds.tree, uint256(index) + 1, bounds.end, bounds.endPath, depth)
        ) revert InvalidPath(id);
    }

    /// @dev Moves challenge `id`, whose index is past its checkpoint's last range, to that range, `index`, unless it is
    /// published already or another open challenge names it: whether it moved.
    function _move(uint256 id, Challenge storage c, uint32 index) private returns (bool) {
        bytes32 subject = _subject(c, index);
        if (published[subject] || openChallenge[subject] != 0) return false;
        delete openChallenge[_subject(c, c.index)];
        openChallenge[subject] = id;
        c.index = index;
        return true;
    }

    /// @dev The member of the assignment `c`'s checkpoint names, once it held office under its epoch; zero otherwise,
    /// with no schedule over this vault, or for turn zero. Its first revision names the member, whatever release later
    /// revisions moved it to.
    function _named(Challenge storage c) private view returns (address) {
        uint64 turn = c.turn;
        if (turn == 0) return address(0);
        OperatorRegistry registry = vault.registry();
        if (address(registry) == address(0)) return address(0);
        OperatorSchedule schedule = registry.schedule();
        if (address(schedule) == address(0)) return address(0);
        LogHeads heads = schedule.logHeads();
        if (address(heads.vault()) != address(vault)) return address(0);
        (address candidate,) = schedule.revisionOf(turn, c.position, 0);
        if (candidate == address(0) || !heads.boundUnder(turn, c.position, c.epoch)) return address(0);
        return candidate;
    }

    /// @dev Asks the schedule the vault's registry names to promote, as a strike that paused the vault lets it at once;
    /// a refusal leaves it to a later call.
    function _promote() private {
        OperatorRegistry registry = vault.registry();
        if (address(registry) == address(0)) return;
        OperatorSchedule schedule = registry.schedule();
        if (address(schedule) == address(0)) return;
        try schedule.promote() {} catch {}
    }

    /// @dev Whether `path`, of `depth` siblings from the leaf up, leads from `point`'s leaf at `index` to `tree`.
    function _proves(bytes32 tree, uint256 index, Point memory point, bytes32[] calldata path, uint256 depth)
        private
        pure
        returns (bool)
    {
        if (path.length != depth) return false;
        bytes32 node = keccak256(abi.encodePacked("engine.checkpoint.point.v1", point.seq, point.prefix));
        for (uint256 i; i < depth; ++i) {
            node = index & 1 == 0 ? keccak256(abi.encode(node, path[i])) : keccak256(abi.encode(path[i], node));
            index >>= 1;
        }
        return node == tree;
    }

    /// @dev Whether `data`, an entry's first piece, opens as the command at `seq`: `{"seq":`, the seq in decimal with no
    /// leading zero, then `,"ts":`.
    function _opens(bytes calldata data, uint64 seq) private pure returns (bool) {
        if (data.length < 15 || bytes7(data[:7]) != bytes7('{"seq":')) return false;
        uint256 value;
        uint256 i = 7;
        for (; i < data.length && i < 28; ++i) {
            uint8 digit = uint8(data[i]);
            if (digit < 0x30 || digit > 0x39) break;
            if (i > 7 && value == 0) return false;
            value = value * 10 + (digit - 0x30);
        }
        if (i == 7 || data.length - i < 6) return false;
        return value == seq && bytes6(data[i:i + 6]) == bytes6(',"ts":');
    }

    /// @dev SHA-256 of the first `headLength` bytes of `head` followed by `data`, through the precompile, in memory past
    /// the free memory pointer, which it leaves where it was.
    function _sha256(bytes32 head, uint256 headLength, bytes calldata data) private view returns (bytes32 hash) {
        assembly ("memory-safe") {
            let ptr := mload(0x40)
            mstore(ptr, head)
            calldatacopy(add(ptr, headLength), data.offset, data.length)
            if iszero(staticcall(gas(), 0x02, ptr, add(headLength, data.length), 0x00, 0x20)) {
                revert(0, 0)
            }
            hash := mload(0x00)
        }
    }

    /// @dev The command prefix after `prefix` extended by the command identity `entry`:
    /// SHA-256 of `engine.log.command-prefix.v1 ‖ prefix ‖ entry`.
    function _extend(bytes32 prefix, bytes32 entry) private view returns (bytes32 hash) {
        bytes32 domain = bytes32("engine.log.command-prefix.v1");
        assembly ("memory-safe") {
            let ptr := mload(0x40)
            mstore(ptr, domain)
            mstore(add(ptr, 28), prefix)
            mstore(add(ptr, 60), entry)
            if iszero(staticcall(gas(), 0x02, ptr, 92, 0x00, 0x20)) { revert(0, 0) }
            hash := mload(0x00)
        }
    }
}
