// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";
import {Math} from "@openzeppelin-contracts/utils/math/Math.sol";

import {ARB_SYS, ArbSys} from "./ArbSys.sol";
import {BondBurn} from "./BondBurn.sol";
import {BondEscrow} from "./BondEscrow.sol";
import {BondHolds} from "./BondHolds.sol";
import {CheckpointHolds} from "./CheckpointHolds.sol";
import {CheckpointStore} from "./CheckpointStore.sol";
import {LogHeads} from "./LogHeads.sol";
import {OperatorRegistry} from "./OperatorRegistry.sol";
import {OperatorSchedule} from "./OperatorSchedule.sol";
import {Staking} from "./Staking.sol";
import {Vault} from "./Vault.sol";

/// @title PriceVote
/// @notice Challenges of the venue quotes the vault's checkpoints price from, settled by a vote of MONKEY stakers.
/// Anyone may bond a challenge naming one quote the log records, by its command's seq, market, source, mid, time and
/// contract, in the range of a checkpoint the vault holds inside its challenge window: after the checkpoint's parent, up
/// to its own seq. The challenge holds the checkpoint and every later one (`CheckpointHolds`) until it resolves. One
/// challenge of a quote is open at a time, and a quote once upheld or rejected is never challenged again under the
/// signer epoch its checkpoint was signed under (`subjectOf`). A quote is every field the challenge names, so a
/// challenge naming another mid or time of the same command, market and source is a subject of its own and blocks
/// nothing a challenge of the logged quote does.
/// @notice The bond is the price bond in force, read from the bond escrow, which raises it after each lost or
/// inconclusive challenge and lowers it back over time.
/// @notice Each challenge specifies the rule set version that its challenger read, and `maxBond`, the most that the
/// challenger pays as the bond. The contract rejects a challenge whose rule set version is no longer current when the
/// challenge lands. The contract also rejects a challenge when the bond is above `maxBond`. A challenger is therefore
/// never judged by a rule set that it did not read, and never pays more than it agreed to.
/// @notice Stakers judge whether the quote lay outside the tolerance of its asset class around the market's reference
/// prices within the reference window, by the rule set in force when the challenge opened (`rulesOf`). Each commits a
/// hidden answer, then reveals it: outside, inside or inconclusive. A staker's weight is its stake and pending unstake at
/// the block before the challenge opened (`Staking.weightAt`). A commitment reserves the most a loss slashes,
/// `slashBps` of the weight, from the stake no other reservation holds, and counts only the weight that reservation
/// covers, so stake another open vote reserved counts once.
/// @notice From the reveal's end anyone resolves the challenge. A vote has quorum when the weight revealed is at least
/// `quorumBps` of the total weight. A vote in which no weight is revealed never has quorum. With quorum, an outside
/// majority upholds the challenge. The checkpoint's signer epoch is then struck through the vault's checkpoint store,
/// and the bond returns to the challenger. The member that the checkpoint identifies loses its whole self-bond.
/// `bondBurnBps` of the self-bond is held for the member's appeal (`BondHolds`), and the challenger is paid the rest.
/// The held share is burned unless MONKEY stakers uphold the appeal (`BondAppeal`). While the strike paused the vault,
/// the schedule is asked to promote at once. A member that challenges its own quote wins back only the part of its
/// self-bond that is not held. An inside majority rejects the challenge. The hold then ends, and the bond is
/// forfeited to the inside voters. Anything else is inconclusive. The hold then ends, and the escrow forfeits its
/// inconclusive share of the bond. With quorum, the forfeit goes to every voter that revealed. Without
/// quorum it pays no one who could have opened or voted in the challenge: it goes to the vault as house capital
/// (`Vault.bookSurplus`), or, once the vault's exit has started and it takes no deposits, to the vault's governance,
/// where `Vault.releaseHouseRemainder` sends the house remainder. A challenge therefore costs at least the forfeit
/// whoever opens it, the member the checkpoint names included.
/// @notice The losing side's voters each lose `slashBps` of their counted weight and every commitment left unrevealed
/// loses `UNREVEALED_SLASH_BPS`, from its reservation; the slashed MONKEY is shared by the voters paid, pro rata to
/// their counted weight. A vote without quorum pays no voter, and its slashes stay here: a member challenging its own
/// quote gains nothing from the silent voters. A slash the staking contract refuses, as it does once the registry
/// follows another vault, slashes nothing and still releases the reservation. A challenge whose checkpoint the vault
/// no longer holds, because another dispute struck it, is closed by anyone: its hold released, its bond returned and
/// no one slashed.
/// @dev No admin and no upgrade. The vault's timelock may only set new rule values within the bounds the constructor
/// fixed, each set kept under a new version. The vault must name this contract among its dispute contracts, its store
/// must name the vault's holds, and the vault must name the operator registry whose staking contract weighs the votes.
contract PriceVote is BondHolds {
    using SafeERC20 for IERC20;

    /// @notice A challenge's state.
    enum Status {
        None,
        Open,
        Resolved,
        Closed
    }

    /// @notice How a resolved challenge ended.
    enum Outcome {
        None,
        Upheld,
        Rejected,
        Inconclusive
    }

    /// @notice A voter's answer: whether the quote lay outside its tolerance, inside it, or cannot be judged. `None` is
    /// never a valid answer.
    enum Answer {
        None,
        Outside,
        Inside,
        Inconclusive
    }

    /// @dev A voter's shares of its reservation, in total, in generation `generation`.
    struct Shares {
        uint256 total;
        uint64 generation;
    }

    /// @dev One commitment's shares of its voter's reservation, minted in generation `generation`.
    struct Share {
        uint256 amount;
        uint64 generation;
    }

    /// @notice A quote the log records: the command at `seq` priced `market` from `source` at `mid`, as the engine's
    /// decimal text, effective at `ts` in milliseconds, for futures contract `contractCode` (empty for none).
    struct Quote {
        uint64 seq;
        uint32 market;
        string source;
        string mid;
        uint64 ts;
        string contractCode;
    }

    /// @notice The vote's periods, in seconds, its quorum as a share of the total weight, and the share of its counted
    /// weight a losing voter loses, both in basis points.
    struct Terms {
        uint64 commit;
        uint64 reveal;
        uint16 quorumBps;
        uint16 slashBps;
    }

    /// @notice The bounds every rule set keeps: its reference window, in seconds, from `minWindow` to `maxWindow`, and
    /// each tolerance from 1 to `maxToleranceBps` basis points.
    struct RuleBounds {
        uint32 minWindow;
        uint32 maxWindow;
        uint16 maxToleranceBps;
    }

    /// @notice A rule set: the reference window, the seconds either side of a quote's effective time whose reference
    /// prices judge it, and the tolerance of each asset class in basis points, in the engine's `AssetClass` order: FX,
    /// index, commodity, equity, ETF, bond, rates, crypto.
    struct Rules {
        uint32 window;
        uint16[8] toleranceBps;
    }

    /// @notice A challenge: who bonded it, the checkpoint at `checkpointSeq` it holds, as posted at `postedAt` under
    /// signer epoch `epoch` with turn assignment `turn` and `position` and points root `points`, and the quote it names,
    /// whose `subject` keys it. Commitments are taken until `commitEnds` and reveals until `revealEnds`, weighted at
    /// `snapshotBlock` by `staking`, against `totalWeight`, under rule set `rulesVersion`; the bond is escrow bond
    /// `bondId`, holding `bond`. Once resolved: the counted weight revealed for each answer and in all, the weight the
    /// paid voters share by (`payoutWeight`), the USDC the bond forfeited, the MONKEY slashed so far (`pool`), and the
    /// member the checkpoint names where an upheld outcome slashes it. Without quorum the forfeit goes to the vault, or
    /// its governance once its exit has started, and the pool pays no one.
    struct Challenge {
        address challenger;
        uint64 checkpointSeq;
        Status status;
        Outcome outcome;
        bool quorum;
        uint64 epoch;
        uint64 postedAt;
        uint64 turn;
        uint16 position;
        uint64 snapshotBlock;
        uint64 commitEnds;
        uint64 revealEnds;
        bytes32 points;
        bytes32 subject;
        Staking staking;
        address member;
        uint256 bondId;
        uint256 bond;
        uint256 rulesVersion;
        uint256 totalWeight;
        uint256 outside;
        uint256 inside;
        uint256 inconclusive;
        uint256 revealed;
        uint256 payoutWeight;
        uint256 forfeited;
        uint256 pool;
        Quote quote;
    }

    /// @notice A voter's commitment in a challenge: its counted weight and the stake it reserved, its answer once
    /// revealed, whether it is settled and what settling slashed, and the MONKEY and USDC it has claimed.
    struct Vote {
        bytes32 commitment;
        uint256 counted;
        uint256 reserved;
        Answer answer;
        bool settled;
        uint256 slashed;
        uint256 claimedMonkey;
        uint256 claimedUsdc;
    }

    uint256 public constant BPS = 10_000;
    /// @notice The share of its counted weight a commitment left unrevealed loses, in basis points.
    uint16 public constant UNREVEALED_SLASH_BPS = 100;
    /// @notice The most `slashBps` may be.
    uint16 public constant MAX_SLASH_BPS = 5_000;
    /// @notice The bounds on the commit and reveal periods, in seconds.
    uint64 public constant MIN_PERIOD = 1 minutes;
    uint64 public constant MAX_PERIOD = 7 days;
    /// @notice The most a reference window's bound may be, in seconds.
    uint32 public constant MAX_WINDOW = 1 hours;
    /// @notice The gas that a strike keeps for the promotion that it asks for after it paused the vault. `FaultProof`
    /// keeps the same. At the member limit, the promotion takes about 8.9M gas. That figure has the promotion read
    /// every member in full, with every member's standby key at the deepest vouch chain (`StandbyLineage.MAX_DEPTH`).
    /// The reserve leaves room to spare, so a caller's gas estimate cannot let the resolution land with its promotion
    /// starved.
    uint256 public constant PROMOTION_GAS = 10_000_000;
    /// @notice The most bytes a quote's source and contract code each take, and its mid.
    uint256 public constant MAX_SOURCE_BYTES = 32;
    uint256 public constant MAX_CONTRACT_BYTES = 32;
    uint256 public constant MAX_MID_BYTES = 64;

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
    uint64 private immutable commitPeriod;
    uint64 private immutable revealPeriod;
    uint16 private immutable quorumBps;
    uint16 private immutable slashBps;
    uint32 private immutable minWindow;
    uint32 private immutable maxWindow;
    uint16 private immutable maxToleranceBps;
    /// @notice The share of each slashed self-bond that is held for the member's appeal and burned unless the appeal
    /// is upheld, in basis points, from 1 to 9,999.
    uint16 public immutable bondBurnBps;

    /// @notice The challenges opened so far; ids run from 1.
    uint256 public challengeCount;
    /// @notice The rule set in force: the latest version set.
    uint256 public rulesVersion;
    mapping(uint256 version => Rules) private ruleSets;
    mapping(uint256 id => Challenge) private challenges;
    mapping(uint256 id => mapping(address voter => Vote)) private votes;
    /// @notice The open challenge of each subject (`subjectOf`), zero for none.
    mapping(bytes32 subject => uint256 id) public openChallenge;
    /// @notice Whether each subject's challenge was upheld or rejected.
    mapping(bytes32 subject => bool) public decided;
    /// @dev Each voter's unsettled commitments' shares of this contract's one reservation on it, in `Staking`, and the
    /// generation they were minted in. A self-bond slash cuts the reservation without telling this contract; shares
    /// spread the cut over every commitment, whatever order they settle in. A cut that empties the reservation leaves
    /// its shares worth nothing, and the next commitment starts a new generation they do not dilute.
    mapping(address voter => Shares) private sharesOf;
    mapping(uint256 id => mapping(address voter => Share)) private shareOf;

    /// @notice The timelock set rule set `version`: a reference window of `window` seconds either side of a quote's
    /// effective time, and each asset class's tolerance.
    event RulesSet(uint256 indexed version, uint32 window, uint16[8] toleranceBps);
    /// @notice `challenger` bonded challenge `id` of `quote`, holding checkpoint `checkpointSeq`, posting `bond` USDC
    /// base units as escrow bond `bondId`; votes weigh at `snapshotBlock` and judge by rule set `rulesVersion`,
    /// commitments close at `commitEnds` and reveals at `revealEnds`.
    event Challenged(
        uint256 indexed id,
        uint64 indexed checkpointSeq,
        address indexed challenger,
        Quote quote,
        uint256 bondId,
        uint256 bond,
        uint256 rulesVersion,
        uint64 snapshotBlock,
        uint64 commitEnds,
        uint64 revealEnds
    );
    /// @notice `voter` committed in challenge `id` with `counted` weight, reserving `reserved` of its stake.
    event Committed(uint256 indexed id, address indexed voter, uint256 counted, uint256 reserved);
    /// @notice `voter` revealed `answer` in challenge `id`, adding `counted` to its tally.
    event Revealed(uint256 indexed id, address indexed voter, Answer answer, uint256 counted);
    /// @notice Challenge `id` resolved as `outcome`, with or without `quorum`, on the counted weight revealed for each
    /// answer; the bond forfeited `forfeited` USDC base units, and `member`, the member the checkpoint names where the
    /// outcome reaches it, lost `memberSlashed` of its self-bond. `bondBurnBps` of `memberSlashed` was held for the
    /// member's appeal, and the rest was paid to the challenger.
    event Resolved(
        uint256 indexed id,
        Outcome outcome,
        bool quorum,
        uint256 outside,
        uint256 inside,
        uint256 inconclusive,
        uint256 forfeited,
        address member,
        uint256 memberSlashed
    );
    /// @notice Challenge `id` was closed, its checkpoint no longer held by the vault, and its bond returned.
    event ChallengeClosed(uint256 indexed id);
    /// @notice `voter`'s commitment in challenge `id` was settled: `slashed` of its stake slashed and the rest of its
    /// reservation released.
    event Settled(uint256 indexed id, address indexed voter, uint256 slashed);
    /// @notice `voter` claimed `monkey` MONKEY base units and `usdc` USDC base units, credited in the escrow, from
    /// challenge `id`.
    event Claimed(uint256 indexed id, address indexed voter, uint256 monkey, uint256 usdc);

    error InvalidCommitPeriod(uint64 period);
    error InvalidRevealPeriod(uint64 period);
    error InvalidQuorum(uint16 bps);
    error InvalidSlash(uint16 bps);
    error InvalidWindowBounds(uint32 minWindow, uint32 maxWindow);
    error InvalidToleranceBound(uint16 maxToleranceBps);
    error InvalidWindow(uint32 window);
    error InvalidTolerance(uint256 class, uint16 bps);
    error WrongVault();
    error NoHolds();
    error NotTimelock();
    error UnknownRules(uint256 version);
    /// @notice The vault names no operator registry, so no staking contract weighs a vote.
    error NoRegistry();
    /// @notice The challenge specifies rule set version `expected`, but the current version is `current`.
    error RulesChanged(uint256 expected, uint256 current);
    /// @notice The price bond is above the most that the challenger pays. `bond` is the price bond and `maxBond` is the
    /// challenger's maximum, both in USDC base units.
    error BondAboveMax(uint256 bond, uint256 maxBond);
    /// @notice The vault does not hold checkpoint `seq` inside its challenge window.
    error NotChallengeable(uint64 seq);
    /// @notice Command `seq` is not in checkpoint `checkpointSeq`'s range.
    error NotInRange(uint64 checkpointSeq, uint64 seq);
    error InvalidQuote();
    error AlreadyDecided(bytes32 subject);
    error AlreadyChallenged(uint256 id);
    error CommitClosed(uint256 id);
    error AlreadyCommitted(uint256 id, address voter);
    /// @notice The voter had no weight at the challenge's snapshot, or none of its stake was free to reserve.
    error NoWeight(uint256 id, address voter);
    error RevealNotOpen(uint256 id, uint64 commitEnds);
    error RevealClosed(uint256 id);
    error NotCommitted(uint256 id, address voter);
    error AlreadyRevealed(uint256 id, address voter);
    error CommitmentMismatch(uint256 id, address voter);
    error NotOpen(uint256 id);
    error RevealNotEnded(uint256 id, uint64 revealEnds);
    error StillHeld(uint256 id);
    error NotResolved(uint256 id);
    error AlreadySettled(uint256 id, address voter);
    /// @notice A slash failed with no reason, as it does when it runs out of gas; a refusal names its reason.
    error SlashFailed(uint256 id, address voter);
    /// @notice The named member's self-bond slash in challenge `id` failed with no reason, as one run out of gas does.
    error BondSlashFailed(uint256 id, address member);
    error NotPayoutVoter(uint256 id, address voter);
    error NothingToClaim(uint256 id, address voter);
    /// @notice A strike that paused the vault had less than `PROMOTION_GAS` left for its promotion.
    error PromotionGasShort(uint256 left);

    /// @param vault_ The vault, already deployed, whose store names its holds.
    /// @param escrow_ The bond escrow over that vault.
    /// @param terms_ The commit and reveal periods, each from `MIN_PERIOD` to `MAX_PERIOD`; the quorum, from 1 to `BPS`;
    /// and the losing voters' slash, from `UNREVEALED_SLASH_BPS` to `MAX_SLASH_BPS`.
    /// @param bounds_ The bounds of every rule set: `1 <= minWindow <= maxWindow <= MAX_WINDOW` and a tolerance bound
    /// from 1 to `BPS`.
    /// @param rules_ The first rule set, version 1, within `bounds_`.
    /// @param bondBurnBps_ The share of each slashed self-bond to hold for the member's appeal, in basis points, from
    /// 1 to 9,999.
    constructor(
        Vault vault_,
        BondEscrow escrow_,
        Terms memory terms_,
        RuleBounds memory bounds_,
        Rules memory rules_,
        uint16 bondBurnBps_
    ) {
        if (terms_.commit < MIN_PERIOD || terms_.commit > MAX_PERIOD) {
            revert InvalidCommitPeriod(terms_.commit);
        }
        if (terms_.reveal < MIN_PERIOD || terms_.reveal > MAX_PERIOD) revert InvalidRevealPeriod(terms_.reveal);
        if (terms_.quorumBps == 0 || terms_.quorumBps > BPS) revert InvalidQuorum(terms_.quorumBps);
        if (terms_.slashBps < UNREVEALED_SLASH_BPS || terms_.slashBps > MAX_SLASH_BPS) {
            revert InvalidSlash(terms_.slashBps);
        }
        if (bounds_.minWindow == 0 || bounds_.minWindow > bounds_.maxWindow || bounds_.maxWindow > MAX_WINDOW) {
            revert InvalidWindowBounds(bounds_.minWindow, bounds_.maxWindow);
        }
        if (bounds_.maxToleranceBps == 0 || bounds_.maxToleranceBps > BPS) {
            revert InvalidToleranceBound(bounds_.maxToleranceBps);
        }
        if (escrow_.vault() != address(vault_) || address(escrow_.usdc()) != address(vault_.usdc())) {
            revert WrongVault();
        }
        CheckpointStore store_ = vault_.checkpointStore();
        CheckpointHolds holds_ = store_.holds();
        if (address(holds_) == address(0)) revert NoHolds();
        vault = vault_;
        store = store_;
        holds = holds_;
        escrow = escrow_;
        usdc = escrow_.usdc();
        (commitPeriod, revealPeriod) = (terms_.commit, terms_.reveal);
        (quorumBps, slashBps) = (terms_.quorumBps, terms_.slashBps);
        (minWindow, maxWindow, maxToleranceBps) = (bounds_.minWindow, bounds_.maxWindow, bounds_.maxToleranceBps);
        bondBurnBps = BondBurn.check(bondBurnBps_);
        _setRules(rules_);
    }

    /// @notice Sets a new rule set within the constructor's bounds, in force for every challenge opened from now under
    /// the next version. Only the vault's timelock may call it.
    /// @dev Reverts `NotTimelock` for any other caller, `InvalidWindow` for a window outside the bounds and
    /// `InvalidTolerance` for a tolerance of zero or past its bound.
    function setRules(Rules calldata rules) external {
        if (msg.sender != address(vault.governance())) revert NotTimelock();
        _setRules(rules);
    }

    /// @notice Bonds a challenge of `quote`, which the command at `quote.seq` in checkpoint `checkpointSeq`'s range
    /// records, holding the checkpoint and every later one until it resolves. The caller pays the price bond in force,
    /// approving this contract for it first. It is paid the whole bond back when the challenge is upheld or closed, the
    /// bond less the escrow's inconclusive share when the vote is inconclusive, and nothing when it is rejected.
    /// @param expectedRules The rule set version that the caller read. The contract rejects the challenge unless this
    /// version is current when the call lands.
    /// @param maxBond The most that the caller pays as the bond, in USDC base units. The contract rejects the challenge
    /// when the price bond is above this amount.
    /// @return id The challenge's id.
    /// @dev Reverts with:
    /// - `RulesChanged` when the current rule set version is not `expectedRules`;
    /// - `BondAboveMax` when the price bond is above `maxBond`;
    /// - `NotChallengeable` unless the vault holds the checkpoint inside its window;
    /// - `NotInRange` unless the quote's seq is after the checkpoint's parent and at most its own;
    /// - `InvalidQuote` unless the quote has a source of 1 to 32 bytes, a contract code of at most 32 bytes and a mid of
    ///   1 to 64 bytes;
    /// - `AlreadyDecided` once the quote was upheld or rejected under the checkpoint's signer epoch;
    /// - `AlreadyChallenged` while a challenge of the quote is open;
    /// - `NoRegistry` while the vault names no registry.
    function challenge(uint64 checkpointSeq, Quote calldata quote, uint256 expectedRules, uint256 maxBond)
        external
        returns (uint256 id)
    {
        uint256 version = rulesVersion;
        if (expectedRules != version) revert RulesChanged(expectedRules, version);
        uint256 amount = escrow.bondOf(BondEscrow.Kind.Price);
        if (amount > maxBond) revert BondAboveMax(amount, maxBond);
        (CheckpointStore.Stored memory record, bytes32 subject) = _admit(checkpointSeq, quote);
        OperatorRegistry registry = vault.registry();
        if (address(registry) == address(0)) revert NoRegistry();
        id = ++challengeCount;
        openChallenge[subject] = id;
        Challenge storage c = challenges[id];
        _record(c, record, checkpointSeq, subject, quote);
        Staking staking = registry.staking();
        uint64 snapshot = uint64(_blockNumber() - 1);
        (c.staking, c.snapshotBlock, c.totalWeight) = (staking, snapshot, staking.totalWeightAt(snapshot));
        uint64 commitEnds = uint64(block.timestamp) + commitPeriod;
        (c.commitEnds, c.revealEnds, c.rulesVersion) = (commitEnds, commitEnds + revealPeriod, version);
        usdc.safeTransferFrom(msg.sender, address(this), amount);
        usdc.forceApprove(address(escrow), amount);
        (c.bondId,) = escrow.post(BondEscrow.Kind.Price, msg.sender);
        c.bond = amount;
        holds.hold(checkpointSeq);
        _emitChallenged(id, c, quote);
    }

    /// @notice Commits the caller's hidden answer to challenge `id` (`commitmentOf`, over a salt only the caller
    /// knows), reserving `slashBps` of its weight at the challenge's snapshot, rounded up, from its stake no other
    /// reservation holds. It counts the weight what it reserved covers, at most its weight.
    /// @dev Reverts `CommitClosed` unless the challenge is open and its commit period has not ended,
    /// `AlreadyCommitted` for a second commitment, and `NoWeight` for a voter with no weight at the snapshot or no stake
    /// free to reserve.
    function commit(uint256 id, bytes32 commitment) external {
        Challenge storage c = challenges[id];
        if (c.status != Status.Open || block.timestamp >= c.commitEnds) revert CommitClosed(id);
        Vote storage v = votes[id][msg.sender];
        if (v.counted != 0) revert AlreadyCommitted(id, msg.sender);
        Staking staking = c.staking;
        uint256 weight = staking.weightAt(msg.sender, c.snapshotBlock);
        if (weight == 0) revert NoWeight(id, msg.sender);
        uint256 bps = slashBps;
        uint256 before = staking.reservations(address(this), msg.sender);
        uint256 reserved = staking.reserve(msg.sender, Math.mulDiv(weight, bps, BPS, Math.Rounding.Ceil));
        uint256 counted = Math.min(weight, reserved * BPS / bps);
        if (counted == 0) revert NoWeight(id, msg.sender);
        (v.commitment, v.counted, v.reserved) = (commitment, counted, reserved);
        _mintShares(id, msg.sender, before, reserved);
        emit Committed(id, msg.sender, counted, reserved);
    }

    /// @notice Reveals the caller's answer to challenge `id` and the salt its commitment hid it under, adding its
    /// counted weight to the answer's tally. A reveal that does not match counts for nothing, so it reverts, and the
    /// voter may reveal again.
    /// @dev Reverts `RevealClosed` unless the challenge is open and its reveal period has not ended, `RevealNotOpen`
    /// before the commit period ends, `NotCommitted` for a voter with no commitment, `AlreadyRevealed` once revealed,
    /// and `CommitmentMismatch` for the answer `None` or an answer and salt the commitment does not hash.
    function reveal(uint256 id, Answer answer, bytes32 salt) external {
        Challenge storage c = challenges[id];
        if (c.status != Status.Open || block.timestamp >= c.revealEnds) revert RevealClosed(id);
        if (block.timestamp < c.commitEnds) revert RevealNotOpen(id, c.commitEnds);
        Vote storage v = votes[id][msg.sender];
        uint256 counted = v.counted;
        if (counted == 0) revert NotCommitted(id, msg.sender);
        if (v.answer != Answer.None) revert AlreadyRevealed(id, msg.sender);
        if (answer == Answer.None || commitmentOf(id, msg.sender, answer, salt) != v.commitment) {
            revert CommitmentMismatch(id, msg.sender);
        }
        v.answer = answer;
        if (answer == Answer.Outside) c.outside += counted;
        else if (answer == Answer.Inside) c.inside += counted;
        else c.inconclusive += counted;
        c.revealed += counted;
        emit Revealed(id, msg.sender, answer, counted);
    }

    /// @notice Resolves challenge `id` once its reveal period has ended. Anyone may call it, once. A checkpoint the vault
    /// no longer holds closes the challenge instead (`close`).
    /// @dev Reverts `NotOpen` unless the challenge is open, `RevealNotEnded` before its reveal period ends,
    /// `BondSlashFailed` when an upheld challenge's slash of the named member's self-bond fails with no reason, and
    /// `PromotionGasShort` when an upheld challenge's strike paused the vault with less than `PROMOTION_GAS` left.
    function resolve(uint256 id) external {
        Challenge storage c = challenges[id];
        if (c.status != Status.Open) revert NotOpen(id);
        if (block.timestamp < c.revealEnds) revert RevealNotEnded(id, c.revealEnds);
        if (!_standing(c)) {
            _close(id, c);
            return;
        }
        (uint256 outside, uint256 inside, uint256 revealed) = (c.outside, c.inside, c.revealed);
        bool quorum = revealed != 0 && revealed * BPS >= c.totalWeight * quorumBps;
        Outcome outcome = quorum && outside * 2 > revealed
            ? Outcome.Upheld
            : quorum && inside * 2 > revealed ? Outcome.Rejected : Outcome.Inconclusive;
        (c.status, c.outcome, c.quorum) = (Status.Resolved, outcome, quorum);
        delete openChallenge[c.subject];
        if (outcome == Outcome.Upheld) {
            _uphold(id, c);
            return;
        }
        if (outcome == Outcome.Rejected) decided[c.subject] = true;
        holds.release(c.checkpointSeq);
        uint256 bondId = c.bondId;
        uint256 forfeited = escrow.settle(
            bondId, outcome == Outcome.Rejected ? BondEscrow.Outcome.Lost : BondEscrow.Outcome.Inconclusive
        );
        c.forfeited = forfeited;
        // A vote without quorum pays no voter: one revealing account, of the challenger's or a member's own, would take
        // the whole forfeit back.
        uint256 weight = outcome == Outcome.Rejected ? inside : quorum ? revealed : 0;
        c.payoutWeight = weight;
        if (weight == 0) _payForfeit(bondId, forfeited);
        emit Resolved(id, outcome, quorum, outside, inside, c.inconclusive, forfeited, address(0), 0);
    }

    /// @notice Closes challenge `id`, whose checkpoint the vault no longer holds as it was challenged, another dispute
    /// having struck it: its hold is released, its bond returned, and every voter's reservation released as it settles.
    /// Anyone may call it.
    /// @dev Reverts `NotOpen` unless the challenge is open, and `StillHeld` while the vault holds the checkpoint.
    function close(uint256 id) external {
        Challenge storage c = challenges[id];
        if (c.status != Status.Open) revert NotOpen(id);
        if (_standing(c)) revert StillHeld(id);
        _close(id, c);
    }

    /// @notice Settles `voter`'s commitment in challenge `id` once the challenge is resolved or closed: a voter on the
    /// losing side loses `slashBps` of its counted weight, and one that never revealed `UNREVEALED_SLASH_BPS`, unless the
    /// challenge closed; the rest of its reservation is released. Anyone may call it, once per voter. A slash the
    /// staking contract refuses, as once the registry follows another vault, slashes nothing.
    /// @dev Reverts `NotResolved` before the challenge resolves or closes, `NotCommitted` for a voter with no
    /// commitment, `AlreadySettled` once settled, and `SlashFailed` for a slash that failed with no reason.
    function settle(uint256 id, address voter) external {
        Challenge storage c = challenges[id];
        _requireEnded(id, c);
        Vote storage v = votes[id][voter];
        if (v.counted == 0) revert NotCommitted(id, voter);
        if (v.settled) revert AlreadySettled(id, voter);
        _settle(id, c, voter, v);
    }

    /// @notice Pays the caller its share of challenge `id` as one of the voters it pays: the outside voters of an upheld
    /// challenge, the inside voters of a rejected one, and every voter that revealed in an inconclusive one with quorum.
    /// A vote without quorum pays no voter. It takes its share of the slashed MONKEY so far, by counted weight, less what
    /// it took before, so it may claim again as losers settle, and once its share of the forfeited bond, credited in the
    /// escrow for the caller's `BondEscrow.claim`. It settles the caller first.
    /// @dev Reverts `NotResolved` before the challenge resolves or closes, `NotPayoutVoter` for a caller the outcome
    /// does not pay, and `NothingToClaim` when its share has nothing new.
    function claim(uint256 id) external {
        Challenge storage c = challenges[id];
        _requireEnded(id, c);
        Vote storage v = votes[id][msg.sender];
        if (!_pays(c, v.answer)) revert NotPayoutVoter(id, msg.sender);
        if (!v.settled) _settle(id, c, msg.sender, v);
        (uint256 counted, uint256 weight) = (v.counted, c.payoutWeight);
        uint256 monkey = Math.mulDiv(c.pool, counted, weight) - v.claimedMonkey;
        uint256 paid = Math.mulDiv(c.forfeited, counted, weight) - v.claimedUsdc;
        if (monkey == 0 && paid == 0) revert NothingToClaim(id, msg.sender);
        v.claimedMonkey += monkey;
        v.claimedUsdc += paid;
        emit Claimed(id, msg.sender, monkey, paid);
        if (paid != 0) escrow.pay(c.bondId, msg.sender, paid);
        if (monkey != 0) c.staking.monkey().safeTransfer(msg.sender, monkey);
    }

    /// @notice Challenge `id`, with the quote it names.
    function challengeOf(uint256 id) external view returns (Challenge memory) {
        return challenges[id];
    }

    /// @notice `voter`'s commitment in challenge `id`.
    function voteOf(uint256 id, address voter) external view returns (Vote memory) {
        return votes[id][voter];
    }

    /// @notice Rule set `version`.
    /// @dev Reverts `UnknownRules` for a version not set.
    function rulesOf(uint256 version) external view returns (Rules memory) {
        if (version == 0 || version > rulesVersion) revert UnknownRules(version);
        return ruleSets[version];
    }

    /// @notice The vote's periods, quorum and losing slash.
    function terms() external view returns (Terms memory) {
        return Terms(commitPeriod, revealPeriod, quorumBps, slashBps);
    }

    /// @notice The bounds every rule set keeps.
    function ruleBounds() external view returns (RuleBounds memory) {
        return RuleBounds(minWindow, maxWindow, maxToleranceBps);
    }

    /// @notice The commitment `voter` makes to `answer` in challenge `id` under `salt`, as `commit` takes it and
    /// `reveal` checks it.
    function commitmentOf(uint256 id, address voter, Answer answer, bytes32 salt) public pure returns (bytes32) {
        return keccak256(abi.encode(id, voter, uint8(answer), salt));
    }

    /// @notice A challenge's subject: `quote`, every field of it, in a checkpoint signed under signer epoch `epoch`.
    /// Another mid or time of the same command, market and source is another subject, and so is a history posted under
    /// a later epoch, after a strike.
    function subjectOf(uint64 epoch, Quote calldata quote) public pure returns (bytes32) {
        return keccak256(abi.encode(epoch, quote));
    }

    /// @dev Stores `rules` as the next version, reverting unless it keeps the bounds.
    function _setRules(Rules memory rules) private {
        if (rules.window < minWindow || rules.window > maxWindow) revert InvalidWindow(rules.window);
        for (uint256 i; i < 8; ++i) {
            uint16 bps = rules.toleranceBps[i];
            if (bps == 0 || bps > maxToleranceBps) revert InvalidTolerance(i, bps);
        }
        uint256 version = ++rulesVersion;
        ruleSets[version] = rules;
        emit RulesSet(version, rules.window, rules.toleranceBps);
    }

    /// @dev The record of checkpoint `checkpointSeq` and `quote`'s subject, reverting unless the quote may be challenged
    /// in it (`challenge`).
    function _admit(uint64 checkpointSeq, Quote calldata quote)
        private
        view
        returns (CheckpointStore.Stored memory record, bytes32 subject)
    {
        record = store.checkpointAt(checkpointSeq);
        if (record.signer == address(0) || store.payableFrom(checkpointSeq) <= block.timestamp) {
            revert NotChallengeable(checkpointSeq);
        }
        (, uint64 parentSeq,) = store.parentOf(checkpointSeq);
        if (quote.seq <= parentSeq || quote.seq > checkpointSeq) revert NotInRange(checkpointSeq, quote.seq);
        uint256 source = bytes(quote.source).length;
        uint256 mid = bytes(quote.mid).length;
        if (
            source == 0 || source > MAX_SOURCE_BYTES || bytes(quote.contractCode).length > MAX_CONTRACT_BYTES
                || mid == 0 || mid > MAX_MID_BYTES
        ) revert InvalidQuote();
        subject = subjectOf(record.epoch, quote);
        if (decided[subject]) revert AlreadyDecided(subject);
        uint256 open = openChallenge[subject];
        if (open != 0) revert AlreadyChallenged(open);
    }

    /// @dev Emits `Challenged` for challenge `id`, recorded in `c`, of `quote`.
    function _emitChallenged(uint256 id, Challenge storage c, Quote calldata quote) private {
        emit Challenged(
            id,
            c.checkpointSeq,
            c.challenger,
            quote,
            c.bondId,
            c.bond,
            c.rulesVersion,
            c.snapshotBlock,
            c.commitEnds,
            c.revealEnds
        );
    }

    /// @dev Records in `c` the checkpoint at `checkpointSeq`, as the vault holds it in `record`, and the quote.
    function _record(
        Challenge storage c,
        CheckpointStore.Stored memory record,
        uint64 checkpointSeq,
        bytes32 subject,
        Quote calldata quote
    ) private {
        (c.challenger, c.checkpointSeq, c.status, c.subject) = (msg.sender, checkpointSeq, Status.Open, subject);
        (c.epoch, c.postedAt, c.points) = (record.epoch, record.postedAt, record.points);
        (c.turn, c.position) = (record.turn, record.position);
        c.quote = quote;
    }

    /// @dev Ends challenge `id` upheld. The checkpoint's signer epoch is struck while the hold still keeps the
    /// checkpoint unsettled. The hold then ends, and the bond returns to the challenger. The named member's self-bond
    /// is slashed. `bondBurnBps` of it is held for the member's appeal, and the challenger is paid the rest. While the
    /// strike paused the vault, the schedule is asked to promote.
    function _uphold(uint256 id, Challenge storage c) private {
        decided[c.subject] = true;
        (, bool paused) = store.strike(c.epoch);
        holds.release(c.checkpointSeq);
        escrow.settle(c.bondId, BondEscrow.Outcome.Won);
        c.payoutWeight = c.outside;
        address member = _named(c);
        c.member = member;
        uint256 slashed;
        if (member != address(0)) {
            try c.staking.slashBond(member, type(uint256).max, address(this)) returns (uint256 taken) {
                slashed = taken;
                IERC20 monkey = c.staking.monkey();
                uint256 rest = _hold(member, c.epoch, taken, bondBurnBps);
                if (rest != 0) monkey.safeTransfer(c.challenger, rest);
            } catch (bytes memory reason) {
                // A refusal names its reason; a call that failed with none, as one run out of gas does, would let the
                // resolver spare the member's self-bond.
                if (reason.length == 0) revert BondSlashFailed(id, member);
            }
        }
        emit Resolved(id, Outcome.Upheld, true, c.outside, c.inside, c.inconclusive, 0, member, slashed);
        if (paused) {
            if (gasleft() < PROMOTION_GAS) revert PromotionGasShort(gasleft());
            _promote();
        }
    }

    /// @dev Closes challenge `id` with its bond returned.
    function _close(uint256 id, Challenge storage c) private {
        c.status = Status.Closed;
        delete openChallenge[c.subject];
        holds.release(c.checkpointSeq);
        escrow.settle(c.bondId, BondEscrow.Outcome.Won);
        emit ChallengeClosed(id);
    }

    /// @dev Pays `amount`, the forfeit of bond `bondId` in a vote without quorum, as house capital. Before the vault's
    /// exit starts it is credited to the vault in the escrow, then paid to it and booked as surplus; either of the last
    /// two that fails is left to anyone's later `BondEscrow.claim(vault)` and `Vault.bookSurplus`. From the exit's
    /// start the vault takes no deposits, so a surplus booked or sent to it could never leave once it settles; the
    /// forfeit is credited to the vault's governance, the timelock, where `Vault.releaseHouseRemainder` sends the house
    /// remainder, and paid to it.
    function _payForfeit(uint256 bondId, uint256 amount) private {
        if (amount == 0) return;
        if (vault.exitStartedAt() != 0) {
            address governance = address(vault.governance());
            escrow.pay(bondId, governance, amount);
            try escrow.claim(governance) {} catch {}
            return;
        }
        escrow.pay(bondId, address(vault), amount);
        try escrow.claim(address(vault)) {
            try vault.bookSurplus() {} catch {}
        } catch {}
    }

    /// @dev Settles `voter`'s commitment `v` in challenge `id`: slashes what its side or silence loses, bounded by what
    /// is left of its reservation, which a self-bond slash may have cut, into the challenge's pool, which a vote
    /// without quorum pays no one; then releases the rest of its reservation.
    function _settle(uint256 id, Challenge storage c, address voter, Vote storage v) private {
        v.settled = true;
        Staking staking = c.staking;
        // The shares' worth, which rounding can lift a little past what this commitment reserved, is released whole.
        uint256 held = _burnShares(id, voter, staking.reservations(address(this), voter));
        uint256 due = Math.min(held, v.counted * _slashBpsOf(c, v.answer) / BPS);
        uint256 slashed;
        if (due != 0) {
            try staking.slash(voter, due, address(this)) {
                slashed = due;
                c.pool += due;
            } catch (bytes memory reason) {
                if (reason.length == 0) revert SlashFailed(id, voter);
            }
        }
        v.slashed = slashed;
        if (held > slashed) staking.release(voter, held - slashed);
        emit Settled(id, voter, slashed);
    }

    /// @dev Mints `voter`'s commitment in challenge `id` its shares of the reservation, which `reserved` raised from
    /// `before`: as many as `reserved` is worth at the shares' value, or `reserved` itself in a generation with none.
    function _mintShares(uint256 id, address voter, uint256 before, uint256 reserved) private {
        Shares storage shares = sharesOf[voter];
        uint256 total = shares.total;
        if (before == 0 && total != 0) {
            // A cut emptied the reservation: the older shares are worth nothing, and stay out of the new generation.
            ++shares.generation;
            total = 0;
        }
        uint256 minted = total == 0 ? reserved : Math.mulDiv(reserved, total, before);
        shares.total = total + minted;
        shareOf[id][voter] = Share(minted, shares.generation);
    }

    /// @dev Burns `voter`'s shares in challenge `id`, returning what they hold of the reservation, `held` in all.
    function _burnShares(uint256 id, address voter, uint256 held) private returns (uint256) {
        Share memory share = shareOf[id][voter];
        Shares storage shares = sharesOf[voter];
        uint256 total = shares.total;
        if (share.generation != shares.generation || total == 0) return 0;
        shares.total = total - share.amount;
        return Math.mulDiv(share.amount, held, total);
    }

    /// @dev The share of its counted weight a voter whose answer was `answer` loses in challenge `c`: `slashBps` on the
    /// losing side, `UNREVEALED_SLASH_BPS` unrevealed, and nothing in a closed challenge or otherwise.
    function _slashBpsOf(Challenge storage c, Answer answer) private view returns (uint256) {
        if (c.status != Status.Resolved) return 0;
        if (answer == Answer.None) return UNREVEALED_SLASH_BPS;
        Outcome outcome = c.outcome;
        if (outcome == Outcome.Upheld && answer == Answer.Inside) return slashBps;
        if (outcome == Outcome.Rejected && answer == Answer.Outside) return slashBps;
        return 0;
    }

    /// @dev Whether challenge `c` pays a voter whose answer was `answer`.
    function _pays(Challenge storage c, Answer answer) private view returns (bool) {
        if (c.status != Status.Resolved || answer == Answer.None || !c.quorum) return false;
        Outcome outcome = c.outcome;
        if (outcome == Outcome.Upheld) return answer == Answer.Outside;
        if (outcome == Outcome.Rejected) return answer == Answer.Inside;
        return true;
    }

    /// @dev Reverts `NotResolved` unless challenge `id` is resolved or closed.
    function _requireEnded(uint256 id, Challenge storage c) private view {
        Status status = c.status;
        if (status != Status.Resolved && status != Status.Closed) revert NotResolved(id);
    }

    /// @dev Whether the vault still holds the checkpoint `c` challenged, as it was posted: one posted again at its seq,
    /// under another signer epoch or at another time or points, is another.
    function _standing(Challenge storage c) private view returns (bool) {
        CheckpointStore.Stored memory record = store.checkpointAt(c.checkpointSeq);
        return record.signer != address(0) && record.epoch == c.epoch && record.postedAt == c.postedAt
            && record.points == c.points;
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

    /// @dev The number of the block this call runs in, by the clock `Staking` keys its history by
    /// (`InputRecords._blockNumber`): `ArbSys.arbBlockNumber` on Arbitrum, else `block.number`.
    function _blockNumber() private view returns (uint256) {
        (bool ok, bytes memory answer) = address(ARB_SYS).staticcall(abi.encodeCall(ArbSys.arbBlockNumber, ()));
        return ok && answer.length == 32 ? abi.decode(answer, (uint256)) : block.number;
    }

    /// @dev Returns whether the vault names `caller` as a dispute contract.
    function _isDisputeContract(address caller) internal view override returns (bool) {
        return vault.isDisputeContract(caller);
    }

    /// @dev Returns the MONKEY token the vault's registry's staking contract holds.
    function _holdToken() internal view override returns (IERC20) {
        return vault.registry().staking().monkey();
    }
}
