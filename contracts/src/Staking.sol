// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";
import {Math} from "@openzeppelin-contracts/utils/math/Math.sol";
import {SafeCast} from "@openzeppelin-contracts/utils/math/SafeCast.sol";
import {ReentrancyGuardTransient} from "@openzeppelin-contracts/utils/ReentrancyGuardTransient.sol";
import {Checkpoints} from "@openzeppelin-contracts/utils/structs/Checkpoints.sol";
import {EnumerableSet} from "@openzeppelin-contracts/utils/structs/EnumerableSet.sol";

import {InputRecords} from "./InputRecords.sol";

/// @dev The registry's custody: the vault it follows.
interface IFollowedVault {
    function vault() external view returns (address);
}

/// @dev What `Staking` asks the vault the registry follows: whether a contract is one of its dispute contracts.
interface IDisputeContracts {
    function isDisputeContract(address account) external view returns (bool);
}

/// @title Staking
/// @notice MONKEY staking for USDC distributions. Holders stake the MONKEY `MonkeyMinter` minted them;
/// each epoch the engine distributes house NAV above its liquidity floor to stakers pro-rata from
/// the staked snapshot, paid in USDC by the vault against a checkpoint proof. This contract is
/// custody only: it holds MONKEY, enforces the unstake cooldown, and emits the events the engine
/// mirrors. `UnstakeCompleted` fires only once the cooldown has passed, and the engine keeps the
/// stake through the cooldown and the snapshot, so exiting stake keeps earning until its mirror
/// lands: the cooldown is the lock-up that prices jumping in just before a snapshot.
/// @notice Delegation: a staker delegates chosen amounts of its undelegated stake to up to
/// `MAX_DELEGATIONS` operator candidates, moves amounts between them, and takes amounts back; the operator registry
/// reads each candidate's live vote total when an election epoch closes. New stake is undelegated,
/// and undelegated stake abstains. `startUnstake` takes undelegated stake first, then reduces the
/// staker's delegations in proportion, so votes drop at `startUnstake`, though the unstaking amount
/// keeps earning through the cooldown. Delegation changes nothing about distributions.
/// @notice Self-bonds: the registry locks a registered candidate's self-bond, which `startUnstake`
/// cannot take while the candidate is registered nor for one cooldown after it leaves.
/// @notice History: each account's stake, its pending unstake and its self-bond, and the totals staked and
/// unstaking, are recorded at every change, keyed by block number (`InputRecords._blockNumber`), so a weight
/// is readable for any past block: an account's own stake with its pending unstake, its self-bond inside its
/// stake (`weightAt`). A read at block n gives the value at the end of block n, after every change in it; only
/// a block before the current one can be read, so a vote reading the block before it opens counts nothing done
/// in the block it opens in.
/// @notice Slashing: only a contract that the vault the registry follows (`OperatorRegistry.vault`) names as one
/// of its dispute contracts (`isDisputeContract`) reserves or slashes stake, so the power follows the registry's
/// custody and a move to another vault ends the old disputes' power; a vault without that view slashes nothing.
/// A dispute contract reserves an account's slashable stake, its stake and pending unstake, up to what no other
/// reservation holds (`reserve`), slashes from its own reservation alone (`slash`): the pending unstake first,
/// then the stake as `startUnstake` takes it, the self-bond's lock shrinking only to the stake left; and
/// releases the rest (`release`). A proven fault of a member slashes its self-bond instead (`slashBond`): up to
/// what its lock covers, from its bonded stake, whatever is reserved, the reservations shrinking to the stake
/// left. An unstake completes only past the reservations on it. A slash sends the MONKEY to the recipient the
/// dispute contract names and emits `Slashed`, which the engine mirrors; nothing else moves a stake without its
/// owner.
/// @notice Input records: `Staked`, `UnstakeCompleted` and `Slashed`, the events the engine mirrors, are counted
/// and hashed as they are emitted (`InputRecords`).
/// @dev Not upgradeable. One pending unstake per account; a further `startUnstake` adds to it and
/// restarts its cooldown. The cooldown must cover at least one distribution epoch: a shorter
/// lock-up would let stake jump in just before a snapshot and leave before it prices. The deployer
/// is the registry, which alone locks and releases self-bonds: deploy it only through
/// `OperatorRegistry`, which creates it. A staker holds at most `MAX_DELEGATIONS` delegations: an unstake or a
/// slash larger than its undelegated stake reduces each of them, and the bound keeps that within a block's gas, so no
/// staker can make its stake too costly to slash; `delegate`, `undelegate` and `redelegate` each touch one or two. An
/// account's
/// reservations are held by at most the dispute contracts that ever reserved on it.
contract Staking is ReentrancyGuardTransient, InputRecords {
    using SafeERC20 for IERC20;
    using EnumerableSet for EnumerableSet.AddressSet;
    using Checkpoints for Checkpoints.Trace208;

    /// @notice The token staked: MONKEY, minted only by `MonkeyMinter`.
    IERC20 public immutable monkey;

    /// @notice How long an unstake waits before it completes, in seconds.
    uint256 public immutable cooldown;

    /// @notice The engine's distribution epoch length, in seconds; the cooldown must cover it.
    uint256 public immutable epoch;

    /// @notice The operator registry that deployed this contract and locks self-bonds.
    address public immutable registry;

    /// @notice The most candidates one account delegates to at once. A slash that reaches delegated stake reduces
    /// every delegation of the account, so the bound keeps a slash within a block's gas whatever the account chose.
    /// It is above the registry's candidate list, `OperatorRegistry.CANDIDATE_LIMIT` and the operator in effect's
    /// place, so a staker can delegate to every listed candidate.
    uint256 public constant MAX_DELEGATIONS = 128;

    struct Unstake {
        uint256 amount;
        uint256 claimableAt;
    }

    /// @notice A candidate's locked self-bond; `releasesAt` is zero while the candidate is
    /// registered, then the time one cooldown after it left.
    struct Bond {
        uint256 amount;
        uint256 releasesAt;
    }

    /// @notice `amount` MONKEY base units of a staker's stake voting for `candidate`.
    struct Delegation {
        address candidate;
        uint256 amount;
    }

    /// @notice MONKEY base units staked per account.
    mapping(address account => uint256 amount) public stakes;

    /// @notice MONKEY base units exiting per account, and when the cooldown passes.
    mapping(address account => Unstake) public unstakes;

    /// @notice MONKEY base units each account delegates to each candidate.
    mapping(address account => mapping(address candidate => uint256 amount)) public delegatedTo;

    /// @notice The part of each account's stake its delegations hold; the rest is undelegated and
    /// abstains.
    mapping(address account => uint256 amount) public delegatedStake;

    /// @notice MONKEY base units delegated to each candidate, across every account.
    mapping(address candidate => uint256 amount) public votes;

    /// @dev The candidates each account delegates a nonzero amount to.
    mapping(address account => EnumerableSet.AddressSet) private delegatedCandidates;

    /// @notice MONKEY base units staked across every account, unstaking amounts excluded.
    uint256 public totalStaked;

    /// @notice Each candidate's self-bond.
    mapping(address candidate => Bond) public bonds;

    /// @notice MONKEY base units in pending unstakes across every account.
    uint256 public totalUnstaking;

    /// @notice The part of each account's stake and pending unstake each dispute contract holds reserved.
    mapping(address holder => mapping(address account => uint256 amount)) public reservations;

    /// @notice The part of each account's stake and pending unstake every reservation together holds; never more
    /// than the two together.
    mapping(address account => uint256 amount) public reserved;

    /// @dev The dispute contracts holding a nonzero reservation on each account.
    mapping(address account => EnumerableSet.AddressSet) private reservers;

    /// @dev Each account's stake, pending unstake and self-bond, by block.
    mapping(address account => Checkpoints.Trace208) private stakeHistory;
    mapping(address account => Checkpoints.Trace208) private unstakingHistory;
    mapping(address account => Checkpoints.Trace208) private bondHistory;

    /// @dev `totalStaked` and `totalUnstaking`, by block.
    Checkpoints.Trace208 private totalStakedHistory;
    Checkpoints.Trace208 private totalUnstakingHistory;

    /// @notice `amount` MONKEY base units staked by `account`.
    event Staked(address indexed account, uint256 amount);

    /// @notice `amount` MONKEY base units marked for unstake by `account`, claimable once the
    /// timestamp passes.
    event UnstakeStarted(address indexed account, uint256 amount, uint256 claimableAt);

    /// @notice `amount` MONKEY base units returned to `account` after the cooldown.
    event UnstakeCompleted(address indexed account, uint256 amount);

    /// @notice `account` delegated `amount` of its undelegated stake to `candidate`.
    event Delegated(address indexed account, address indexed candidate, uint256 amount);

    /// @notice `amount` left `account`'s delegation to `candidate`: back to its undelegated stake at
    /// `undelegate`, or out of its stake at `startUnstake`, which emits this for each delegation it
    /// reduces before its `UnstakeStarted`.
    event Undelegated(address indexed account, address indexed candidate, uint256 amount);

    /// @notice `account` moved `amount` of its delegation to `from` to its delegation to `to`.
    event Redelegated(address indexed account, address indexed from, address indexed to, uint256 amount);

    /// @notice `amount` of `candidate`'s stake locked as its self-bond.
    event BondLocked(address indexed candidate, uint256 amount);

    /// @notice `candidate`'s self-bond of `amount` stays locked until `releasesAt`.
    event BondReleasing(address indexed candidate, uint256 amount, uint256 releasesAt);

    /// @notice Dispute contract `holder` reserved `amount` more of `account`'s stake and pending unstake.
    event StakeReserved(address indexed account, address indexed holder, uint256 amount);

    /// @notice `amount` of `holder`'s reservation on `account` ended without a slash: released by `holder`, by
    /// anyone once `holder` is no longer a dispute contract, or cut by a self-bond slash that left less stake.
    event StakeReleased(address indexed account, address indexed holder, uint256 amount);

    /// @notice Dispute contract `slasher` took `amount` MONKEY base units of `account`'s stake and pending
    /// unstake and sent them to `recipient`: `unstaking` of it from the pending unstake, the rest from the stake,
    /// and the self-bond's lock shrank by `bond`.
    event Slashed(
        address indexed account,
        address indexed slasher,
        address recipient,
        uint256 amount,
        uint256 unstaking,
        uint256 bond
    );

    error ZeroAddress();
    error InvalidAmount(uint256 amount);
    error InsufficientStake(uint256 staked, uint256 amount);
    error NoPendingUnstake();
    error CooldownNotPassed(uint256 claimableAt);
    error CooldownBelowEpoch(uint256 cooldown, uint256 epoch);
    error NotRegistry(address caller);
    error SelfBondLocked(uint256 locked);
    error InsufficientUndelegated(uint256 undelegated, uint256 amount);
    error InsufficientDelegation(uint256 delegated, uint256 amount);
    error SameCandidate(address candidate);
    error TooManyDelegations(uint256 limit);
    error NotDisputeContract(address caller);
    error StillDisputeContract(address holder);
    error InvalidRecipient(address recipient);
    error InsufficientReservation(uint256 reservation, uint256 amount);
    error UnstakeReserved(uint256 reserved);
    error FutureLookup(uint256 blockNumber, uint256 current);

    /// @param monkey_ The MONKEY token `MonkeyMinter` mints.
    /// @param cooldownSeconds_ How long an unstake waits before it completes, in seconds; the
    /// engine records the same value at `InitStaking` so the log names it. Must cover at least
    /// one `epochSeconds_`.
    /// @param epochSeconds_ The engine's distribution epoch length, in seconds.
    constructor(IERC20 monkey_, uint256 cooldownSeconds_, uint256 epochSeconds_) {
        if (address(monkey_) == address(0)) revert ZeroAddress();
        if (cooldownSeconds_ == 0) revert InvalidAmount(cooldownSeconds_);
        if (cooldownSeconds_ < epochSeconds_) revert CooldownBelowEpoch(cooldownSeconds_, epochSeconds_);
        monkey = monkey_;
        cooldown = cooldownSeconds_;
        epoch = epochSeconds_;
        registry = msg.sender;
    }

    modifier onlyRegistry() {
        if (msg.sender != registry) revert NotRegistry(msg.sender);
        _;
    }

    /// @notice Stakes `amount` MONKEY base units from the caller. New stake is undelegated: it abstains
    /// until `delegate` gives it a candidate.
    function stake(uint256 amount) external nonReentrant {
        if (amount == 0) revert InvalidAmount(amount);
        monkey.safeTransferFrom(msg.sender, address(this), amount);
        uint48 at = _clock();
        _setStake(msg.sender, stakes[msg.sender] + amount, at);
        _setTotalStaked(totalStaked + amount, at);
        emit Staked(msg.sender, amount);
        _recordInput(Staked.selector, abi.encode(msg.sender, amount));
    }

    /// @notice Starts unstaking `amount` MONKEY base units; `completeUnstake` returns them once the
    /// cooldown has passed. The amount comes from undelegated stake first; the rest comes from the
    /// caller's delegations in proportion, each reduction emitting `Undelegated`. The amount stops
    /// voting now, but stops counting at the engine's next snapshot only once the cooldown completes
    /// and this event mirrors, so it keeps earning through the cooldown. A locked self-bond stays
    /// staked.
    /// @dev An unstake no larger than the undelegated stake reads no delegation. A larger one costs
    /// gas for each delegation it reduces, more for each it empties (`test_GasOfAnUnstakePerDelegation`
    /// reports both), so a staker with many delegations can undelegate first, each call touching one
    /// or two, to keep the unstake within the block gas limit.
    function startUnstake(uint256 amount) external nonReentrant {
        uint256 staked = stakes[msg.sender];
        if (amount == 0 || amount > staked) revert InsufficientStake(staked, amount);
        uint256 locked = lockedBond(msg.sender);
        if (staked - amount < locked) revert SelfBondLocked(locked);
        uint256 delegated = delegatedStake[msg.sender];
        uint256 undelegated = staked - delegated;
        if (amount > undelegated) {
            uint256 fromDelegations = amount - undelegated;
            delegatedStake[msg.sender] = delegated - fromDelegations;
            _reduceDelegations(msg.sender, delegated, fromDelegations);
        }
        uint48 at = _clock();
        _setStake(msg.sender, staked - amount, at);
        _setTotalStaked(totalStaked - amount, at);
        Unstake storage pending = unstakes[msg.sender];
        _setUnstaking(msg.sender, pending.amount + amount, at);
        _setTotalUnstaking(totalUnstaking + amount, at);
        pending.claimableAt = block.timestamp + cooldown;
        emit UnstakeStarted(msg.sender, amount, pending.claimableAt);
    }

    /// @notice Returns the caller's unstaked MONKEY once the cooldown has passed: all of it, or while
    /// reservations need more than the caller's stake, the part above that need, the rest staying pending.
    function completeUnstake() external nonReentrant {
        Unstake storage pending = unstakes[msg.sender];
        if (pending.amount == 0) revert NoPendingUnstake();
        if (block.timestamp < pending.claimableAt) revert CooldownNotPassed(pending.claimableAt);
        uint256 held = reserved[msg.sender];
        uint256 staked = stakes[msg.sender];
        uint256 kept = held > staked ? held - staked : 0;
        if (kept >= pending.amount) revert UnstakeReserved(held);
        uint256 amount = pending.amount - kept;
        uint48 at = _clock();
        _setUnstaking(msg.sender, kept, at);
        _setTotalUnstaking(totalUnstaking - amount, at);
        if (kept == 0) delete unstakes[msg.sender];
        emit UnstakeCompleted(msg.sender, amount);
        _recordInput(UnstakeCompleted.selector, abi.encode(msg.sender, amount));
        monkey.safeTransfer(msg.sender, amount);
    }

    /// @notice Delegates `amount` of the caller's undelegated stake to `candidate`, adding to any
    /// delegation it already holds there, and refuses a new one past `MAX_DELEGATIONS`. The next election close
    /// counts it.
    function delegate(address candidate, uint256 amount) external {
        if (candidate == address(0)) revert ZeroAddress();
        if (amount == 0) revert InvalidAmount(amount);
        uint256 delegated = delegatedStake[msg.sender];
        uint256 undelegated = stakes[msg.sender] - delegated;
        if (amount > undelegated) revert InsufficientUndelegated(undelegated, amount);
        delegatedStake[msg.sender] = delegated + amount;
        _add(msg.sender, candidate, amount);
        emit Delegated(msg.sender, candidate, amount);
    }

    /// @notice Returns `amount` of the caller's delegation to `candidate` to its undelegated stake.
    function undelegate(address candidate, uint256 amount) external {
        uint256 delegation = delegatedTo[msg.sender][candidate];
        if (amount == 0 || amount > delegation) revert InsufficientDelegation(delegation, amount);
        delegatedStake[msg.sender] -= amount;
        _remove(msg.sender, candidate, delegation, amount);
        emit Undelegated(msg.sender, candidate, amount);
    }

    /// @notice Moves `amount` of the caller's delegation to `from` to `to` in one call; the caller's
    /// delegated stake and the votes' sum stay as they were. A move to a candidate the caller does not delegate to yet
    /// is refused past `MAX_DELEGATIONS`, unless it empties the delegation to `from`.
    function redelegate(address from, address to, uint256 amount) external {
        if (to == address(0)) revert ZeroAddress();
        if (to == from) revert SameCandidate(to);
        uint256 delegation = delegatedTo[msg.sender][from];
        if (amount == 0 || amount > delegation) revert InsufficientDelegation(delegation, amount);
        _remove(msg.sender, from, delegation, amount);
        _add(msg.sender, to, amount);
        emit Redelegated(msg.sender, from, to, amount);
    }

    /// @notice `account`'s delegations, each nonzero, in the order of its candidate list, which
    /// `startUnstake` reduces from the end. Returns every delegation the account holds.
    function delegationsOf(address account) external view returns (Delegation[] memory delegations) {
        EnumerableSet.AddressSet storage candidates = delegatedCandidates[account];
        delegations = new Delegation[](candidates.length());
        for (uint256 i = 0; i < delegations.length; ++i) {
            address candidate = candidates.at(i);
            delegations[i] = Delegation(candidate, delegatedTo[account][candidate]);
        }
    }

    /// @notice Locks `amount` of `candidate`'s stake as its self-bond. Only the registry may call it.
    function lockBond(address candidate, uint256 amount) external onlyRegistry {
        uint256 locked = lockedBond(candidate);
        if (locked != 0) revert SelfBondLocked(locked);
        uint256 staked = stakes[candidate];
        if (staked < amount) revert InsufficientStake(staked, amount);
        bonds[candidate] = Bond(amount, 0);
        bondHistory[candidate].push(_clock(), SafeCast.toUint208(amount));
        emit BondLocked(candidate, amount);
    }

    /// @notice Keeps `candidate`'s self-bond locked for one cooldown from now, then frees it. Only
    /// the registry may call it, when the candidate leaves.
    function releaseBond(address candidate) external onlyRegistry {
        Bond storage bond = bonds[candidate];
        bond.releasesAt = block.timestamp + cooldown;
        emit BondReleasing(candidate, bond.amount, bond.releasesAt);
    }

    /// @notice The part of `candidate`'s stake `startUnstake` cannot take: its self-bond while it is
    /// registered and until one cooldown after it left, then nothing.
    function lockedBond(address candidate) public view returns (uint256) {
        Bond memory bond = bonds[candidate];
        return bond.releasesAt == 0 || block.timestamp < bond.releasesAt ? bond.amount : 0;
    }

    /// @notice Reserves for the calling dispute contract up to `amount` of `account`'s stake and pending unstake
    /// that no reservation holds yet, until it slashes or releases them: an unstake does not complete past them.
    /// @return taken What the call reserved, less than `amount` when less is free.
    function reserve(address account, uint256 amount) external nonReentrant returns (uint256 taken) {
        _requireDisputeContract();
        uint256 held = reserved[account];
        taken = Math.min(amount, stakes[account] + unstakes[account].amount - held);
        if (taken == 0) return 0;
        reserved[account] = held + taken;
        uint256 own = reservations[msg.sender][account];
        if (own == 0) reservers[account].add(msg.sender);
        reservations[msg.sender][account] = own + taken;
        emit StakeReserved(account, msg.sender, taken);
    }

    /// @notice Releases `amount` of the caller's reservation on `account`. A contract that is no longer a
    /// dispute contract may still release.
    function release(address account, uint256 amount) external {
        uint256 own = reservations[msg.sender][account];
        if (amount == 0 || amount > own) revert InsufficientReservation(own, amount);
        _unreserve(msg.sender, account, amount);
    }

    /// @notice Releases the whole of `holder`'s reservation on `account` once `holder` is not a dispute contract
    /// of the vault the registry follows, as after a move to another vault, so no reservation outlives its power
    /// to slash. Anyone may call it.
    function releaseLapsed(address holder, address account) external {
        if (_isDisputeContract(holder)) revert StillDisputeContract(holder);
        uint256 own = reservations[holder][account];
        if (own == 0) revert InsufficientReservation(own, 0);
        _unreserve(holder, account, own);
    }

    /// @notice Slashes `amount` of the calling dispute contract's reservation on `account` and sends it to
    /// `recipient`: from the pending unstake first, then from the stake as `startUnstake` takes it, undelegated
    /// stake first and then the delegations in proportion, the self-bond's lock shrinking only to the stake
    /// left. The reservation falls by `amount`.
    function slash(address account, uint256 amount, address recipient) external nonReentrant {
        _requireDisputeContract();
        _checkRecipient(recipient);
        uint256 own = reservations[msg.sender][account];
        if (amount == 0 || amount > own) revert InsufficientReservation(own, amount);
        _drop(msg.sender, account, amount);
        uint48 at = _clock();
        uint256 pending = unstakes[account].amount;
        uint256 unstaking = Math.min(amount, pending);
        if (unstaking != 0) {
            _setUnstaking(account, pending - unstaking, at);
            _setTotalUnstaking(totalUnstaking - unstaking, at);
            if (pending == unstaking) delete unstakes[account];
        }
        uint256 bondCut = 0;
        if (amount > unstaking) {
            uint256 left = _takeStake(account, amount - unstaking, at);
            uint256 locked = lockedBond(account);
            if (locked > left) {
                bondCut = locked - left;
                _setBond(account, bonds[account].amount - bondCut, at);
            }
        }
        _slashed(account, recipient, amount, unstaking, bondCut);
    }

    /// @notice Slashes up to `amount` of `member`'s self-bond for a proven fault and sends it to `recipient`: as
    /// much as its lock covers, from its bonded stake, undelegated stake first and then the delegations in
    /// proportion, the lock shrinking by it; `type(uint256).max` takes the whole lock. No reservation holds it
    /// back: the reservations on the account shrink in proportion to what each holds, so together they hold no
    /// more than the stake and pending unstake left. Nothing happens without a locked self-bond.
    /// @return taken What the slash took.
    function slashBond(address member, uint256 amount, address recipient)
        external
        nonReentrant
        returns (uint256 taken)
    {
        _requireDisputeContract();
        _checkRecipient(recipient);
        taken = Math.min(amount, lockedBond(member));
        if (taken == 0) return 0;
        uint48 at = _clock();
        _setBond(member, bonds[member].amount - taken, at);
        _takeStake(member, taken, at);
        uint256 slashable = stakes[member] + unstakes[member].amount;
        uint256 held = reserved[member];
        if (held > slashable) _cutReservations(member, held, held - slashable);
        _slashed(member, recipient, taken, 0, taken);
    }

    /// @notice `account`'s stake at the end of block `blockNumber`, its self-bond included and its pending
    /// unstake not. Only a block before the current one can be read.
    function stakeAt(address account, uint256 blockNumber) external view returns (uint256) {
        return stakeHistory[account].upperLookupRecent(_past(blockNumber));
    }

    /// @notice `account`'s pending unstake at the end of block `blockNumber`.
    function unstakingAt(address account, uint256 blockNumber) external view returns (uint256) {
        return unstakingHistory[account].upperLookupRecent(_past(blockNumber));
    }

    /// @notice `account`'s self-bond, as `bonds` holds it, at the end of block `blockNumber`; a bond whose
    /// release time has passed reads as it was until the next change.
    function bondAt(address account, uint256 blockNumber) external view returns (uint256) {
        return bondHistory[account].upperLookupRecent(_past(blockNumber));
    }

    /// @notice `account`'s own weight at the end of block `blockNumber`: its stake, self-bond included, and its
    /// pending unstake.
    function weightAt(address account, uint256 blockNumber) external view returns (uint256) {
        uint48 key = _past(blockNumber);
        return stakeHistory[account].upperLookupRecent(key) + unstakingHistory[account].upperLookupRecent(key);
    }

    /// @notice `totalStaked` at the end of block `blockNumber`.
    function totalStakedAt(uint256 blockNumber) external view returns (uint256) {
        return totalStakedHistory.upperLookupRecent(_past(blockNumber));
    }

    /// @notice `totalUnstaking` at the end of block `blockNumber`.
    function totalUnstakingAt(uint256 blockNumber) external view returns (uint256) {
        return totalUnstakingHistory.upperLookupRecent(_past(blockNumber));
    }

    /// @notice Every account's weight together at the end of block `blockNumber`: the total staked and the
    /// total unstaking.
    function totalWeightAt(uint256 blockNumber) external view returns (uint256) {
        uint48 key = _past(blockNumber);
        return totalStakedHistory.upperLookupRecent(key) + totalUnstakingHistory.upperLookupRecent(key);
    }

    /// @dev Takes `amount` from `account`'s stake, undelegated stake first and then its delegations in
    /// proportion, as `startUnstake` does, and from `totalStaked`; returns the stake left.
    function _takeStake(address account, uint256 amount, uint48 at) private returns (uint256 left) {
        uint256 staked = stakes[account];
        uint256 delegated = delegatedStake[account];
        uint256 undelegated = staked - delegated;
        if (amount > undelegated) {
            uint256 fromDelegations = amount - undelegated;
            delegatedStake[account] = delegated - fromDelegations;
            _reduceDelegations(account, delegated, fromDelegations);
        }
        left = staked - amount;
        _setStake(account, left, at);
        _setTotalStaked(totalStaked - amount, at);
    }

    /// @dev Takes `amount` from the reservations on `account`, which hold `held`, in proportion. From the last
    /// holder in `reservers` order to the first, each gives the amount still to take times its share of the
    /// reservations not yet reduced, rounded down, so the reductions sum to `amount` and none exceeds its
    /// reservation, as `_reduceDelegations` takes from delegations.
    function _cutReservations(address account, uint256 held, uint256 amount) private {
        EnumerableSet.AddressSet storage holders = reservers[account];
        for (uint256 i = holders.length(); i > 0; --i) {
            address holder = holders.at(i - 1);
            uint256 own = reservations[holder][account];
            uint256 taken = Math.mulDiv(amount, own, held);
            held -= own;
            amount -= taken;
            if (taken != 0) _unreserve(holder, account, taken);
        }
    }

    /// @dev Releases `amount` of `holder`'s reservation on `account`.
    function _unreserve(address holder, address account, uint256 amount) private {
        _drop(holder, account, amount);
        emit StakeReleased(account, holder, amount);
    }

    /// @dev Takes `amount` off `holder`'s reservation on `account` and off the account's total reserved.
    function _drop(address holder, address account, uint256 amount) private {
        uint256 left = reservations[holder][account] - amount;
        reservations[holder][account] = left;
        reserved[account] -= amount;
        if (left == 0) reservers[account].remove(holder);
    }

    /// @dev Emits and records a slash of `amount` from `account`, and pays it to `recipient`.
    function _slashed(address account, address recipient, uint256 amount, uint256 unstaking, uint256 bondCut) private {
        emit Slashed(account, msg.sender, recipient, amount, unstaking, bondCut);
        _recordInput(Slashed.selector, abi.encode(account, msg.sender, recipient, amount, unstaking, bondCut));
        monkey.safeTransfer(recipient, amount);
    }

    /// @dev Reverts unless the caller is a dispute contract of the vault the registry follows.
    function _requireDisputeContract() private view {
        if (!_isDisputeContract(msg.sender)) revert NotDisputeContract(msg.sender);
    }

    /// @dev Whether the vault the registry follows names `account` as one of its dispute contracts. Any failure,
    /// a registry or vault that does not answer, a vault without the view or an answer other than true, is no.
    function _isDisputeContract(address account) private view returns (bool) {
        (bool read, bytes memory followed) = registry.staticcall(abi.encodeCall(IFollowedVault.vault, ()));
        if (!read || followed.length != 32) return false;
        address vault = address(uint160(uint256(bytes32(followed))));
        (bool ok, bytes memory answer) =
            vault.staticcall(abi.encodeCall(IDisputeContracts.isDisputeContract, (account)));
        return ok && answer.length == 32 && uint256(bytes32(answer)) == 1;
    }

    /// @dev Reverts for a recipient that is no one or this contract, where slashed MONKEY would be lost.
    function _checkRecipient(address recipient) private view {
        if (recipient == address(0) || recipient == address(this)) revert InvalidRecipient(recipient);
    }

    /// @dev The key of a block read: `blockNumber` when it is before the current block.
    function _past(uint256 blockNumber) private view returns (uint48) {
        uint256 current = _blockNumber();
        if (blockNumber >= current) revert FutureLookup(blockNumber, current);
        return SafeCast.toUint48(blockNumber);
    }

    /// @dev The current block's history key.
    function _clock() private view returns (uint48) {
        return SafeCast.toUint48(_blockNumber());
    }

    function _setStake(address account, uint256 amount, uint48 at) private {
        stakes[account] = amount;
        stakeHistory[account].push(at, SafeCast.toUint208(amount));
    }

    function _setUnstaking(address account, uint256 amount, uint48 at) private {
        unstakes[account].amount = amount;
        unstakingHistory[account].push(at, SafeCast.toUint208(amount));
    }

    function _setBond(address account, uint256 amount, uint48 at) private {
        bonds[account].amount = amount;
        bondHistory[account].push(at, SafeCast.toUint208(amount));
    }

    function _setTotalStaked(uint256 amount, uint48 at) private {
        totalStaked = amount;
        totalStakedHistory.push(at, SafeCast.toUint208(amount));
    }

    function _setTotalUnstaking(uint256 amount, uint48 at) private {
        totalUnstaking = amount;
        totalUnstakingHistory.push(at, SafeCast.toUint208(amount));
    }

    /// @dev Takes `amount` from `account`'s delegations, which hold `delegated`, in proportion. From
    /// the last in `delegationsOf` order to the first, each gives the amount still to take times its
    /// share of the delegations not yet reduced, rounded down: what is left to take never exceeds
    /// what is left delegated, so no reduction exceeds its delegation, and the first gives exactly
    /// what remains, so the reductions sum to `amount`. Walking from the end keeps every index still
    /// to visit in place as emptied delegations leave the list.
    function _reduceDelegations(address account, uint256 delegated, uint256 amount) private {
        EnumerableSet.AddressSet storage candidates = delegatedCandidates[account];
        for (uint256 i = candidates.length(); i > 0; --i) {
            address candidate = candidates.at(i - 1);
            uint256 delegation = delegatedTo[account][candidate];
            uint256 taken = Math.mulDiv(amount, delegation, delegated);
            delegated -= delegation;
            amount -= taken;
            if (taken == 0) continue;
            _remove(account, candidate, delegation, taken);
            emit Undelegated(account, candidate, taken);
        }
    }

    /// @dev Adds `amount` to `account`'s delegation to `candidate` and to its votes; the caller
    /// keeps `delegatedStake`.
    function _add(address account, address candidate, uint256 amount) private {
        uint256 delegation = delegatedTo[account][candidate];
        if (delegation == 0) {
            EnumerableSet.AddressSet storage candidates = delegatedCandidates[account];
            if (candidates.length() >= MAX_DELEGATIONS) revert TooManyDelegations(MAX_DELEGATIONS);
            candidates.add(candidate);
        }
        delegatedTo[account][candidate] = delegation + amount;
        votes[candidate] += amount;
    }

    /// @dev Takes `amount` from `account`'s `delegation` to `candidate` and from its votes, dropping
    /// the candidate from the list once the delegation is empty; the caller keeps `delegatedStake`.
    function _remove(address account, address candidate, uint256 delegation, uint256 amount) private {
        uint256 left = delegation - amount;
        delegatedTo[account][candidate] = left;
        votes[candidate] -= amount;
        if (left == 0) delegatedCandidates[account].remove(candidate);
    }
}
