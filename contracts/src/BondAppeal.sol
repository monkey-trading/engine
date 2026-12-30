// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";
import {Math} from "@openzeppelin-contracts/utils/math/Math.sol";

import {ARB_SYS, ArbSys} from "./ArbSys.sol";
import {BondEscrow} from "./BondEscrow.sol";
import {BondHolds} from "./BondHolds.sol";
import {OperatorRegistry} from "./OperatorRegistry.sol";
import {PriceVote} from "./PriceVote.sol";
import {Staking} from "./Staking.sol";
import {Vault} from "./Vault.sol";

/// @title BondAppeal
/// @notice Lets a member appeal the held share of its slashed self-bond, and lets MONKEY stakers decide the appeal.
/// A dispute contract that slashes a self-bond holds the share it would burn (`BondHolds`). An honest member's fault
/// can look like a cheat's on chain. A data vendor's bad quote, relayed as it came, can uphold a price challenge, and
/// a bug in a release can make every operator that runs it slashable. The strike always stands. The signer stays
/// retired, the next member stays promoted and the checkpoints stay rejected. Only the held share is appealed.
/// @notice The member appeals within `appealPeriod` of the hold, in a later second than the hold, so its block is
/// later than the hold's. It names its grounds and posts a bond. The bond is the escrow's current price bond. Stakers
/// then commit and reveal, weighted by `Staking.weightAt` at the Arbitrum block before the appeal. A vote has quorum
/// when the weight revealed reaches `quorumBps` of the total weight. With quorum, a majority that upholds the appeal
/// returns the held share to the member, who claims the bond back. Any other outcome burns the held share. When the
/// appeal is rejected with quorum, the voters that rejected it share the bond by weight. Without quorum, the bond goes
/// to the vault as house capital, or to the vault's governance once the vault's exit has started. Without this rule,
/// the member's own stake, as the only voter, could take back the whole bond.
/// @notice Votes put stake at risk as the price vote's do. A commitment reserves `slashBps` of the voter's weight
/// from the stake that no other reservation holds, and counts only the weight that reservation covers. Once the appeal
/// is resolved, each voter on the losing side loses `slashBps` of its counted weight, and each commitment left
/// unrevealed loses `UNREVEALED_SLASH_BPS`. The voters on the winning side share the slashed MONKEY by counted weight.
/// A vote without quorum pays no voter, and its slashes stay here.
/// @notice A share that no one appeals within the period is burned at anyone's call (`burnUnappealed`).
/// @dev This contract must be a dispute contract that the vault lists, since only such a contract opens a hold's
/// appeal, reserves stake and releases a hold. It takes its escrow and its vote's terms from the vault's price vote
/// when it is deployed. The appeal's bond is held here in USDC and never passes through the escrow, so a rejected
/// appeal does not raise the escrow's price bond.
contract BondAppeal {
    using SafeERC20 for IERC20;

    /// @notice The grounds an appeal names: an error in a data vendor's quote, or a bug in a release.
    enum Grounds {
        None,
        VendorError,
        ReleaseBug
    }

    /// @notice A voter's answer: uphold the appeal, or reject it.
    enum Answer {
        None,
        Uphold,
        Reject
    }

    /// @notice An appeal's state: open while it is voted on, then upheld, rejected, or ended without quorum.
    enum Status {
        None,
        Open,
        Upheld,
        Rejected,
        NoQuorum
    }

    /// @notice The appeal period from a hold and the commit and reveal periods, each in seconds. The quorum, as a
    /// share of the total weight, and the slash of a losing voter's counted weight, each in basis points.
    struct Terms {
        uint64 appealPeriod;
        uint64 commitPeriod;
        uint64 revealPeriod;
        uint16 quorumBps;
        uint16 slashBps;
    }

    /// @notice An appeal of hold `holdId` in dispute contract `source`, by `member` on `grounds`. It records the
    /// staking contract and the block its weights are read at, and the ends of its commit and reveal periods. It also
    /// records the bond posted and whether the member has claimed it back. It records the total weight at the block,
    /// each answer's revealed weight, the weight that the paid voters share by, and the MONKEY slashed so far
    /// (`pool`).
    struct Appeal {
        address source;
        uint256 holdId;
        address member;
        Grounds grounds;
        Status status;
        bool bondClaimed;
        Staking staking;
        uint64 snapshotBlock;
        uint64 commitEnds;
        uint64 revealEnds;
        uint256 bond;
        uint256 totalWeight;
        uint256 uphold;
        uint256 reject;
        uint256 revealed;
        uint256 payoutWeight;
        uint256 pool;
    }

    /// @notice A voter's commitment in an appeal: its counted weight and what it reserved, its answer once revealed,
    /// whether it has been settled and what that slashed, and what it has claimed in MONKEY and in USDC.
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

    /// @dev The total shares of a voter's reservation, all minted in generation `generation`.
    struct Shares {
        uint256 total;
        uint64 generation;
    }

    /// @dev One commitment's shares of its voter's reservation, minted in generation `generation`.
    struct Share {
        uint256 amount;
        uint64 generation;
    }

    uint256 public constant BPS = 10_000;
    /// @notice The bounds on the appeal period, in seconds.
    uint64 public constant MIN_APPEAL_PERIOD = 1 days;
    uint64 public constant MAX_APPEAL_PERIOD = 30 days;
    /// @notice The share of its counted weight that a commitment left unrevealed loses, in basis points. It is the
    /// price vote's value.
    uint16 public constant UNREVEALED_SLASH_BPS = 100;

    /// @notice The vault whose dispute contracts hold the shares this contract hears appeals of.
    Vault public immutable vault;
    /// @notice The escrow whose price bond an appeal posts.
    BondEscrow public immutable escrow;
    /// @notice The vault's USDC, which an appeal's bond is paid in.
    IERC20 public immutable usdc;
    uint64 public immutable appealPeriod;
    uint64 public immutable commitPeriod;
    uint64 public immutable revealPeriod;
    uint16 public immutable quorumBps;
    uint16 public immutable slashBps;

    /// @notice The number of appeals made. Appeal ids run from 1 to this count.
    uint256 public appealCount;
    /// @notice The USDC that appeals without quorum owe as house capital and that `payHouse` has not paid yet.
    uint256 public houseOwed;
    /// @notice The appeal of hold `holdId` in dispute contract `source`, zero for none.
    mapping(address source => mapping(uint256 holdId => uint256 id)) public appealOf;
    mapping(uint256 id => Appeal) private appeals;
    mapping(uint256 id => mapping(address voter => Vote)) private votes;
    /// @dev The shares that each voter's unsettled commitments hold of this contract's reservation on the voter in
    /// `Staking`. A self-bond slash can cut the reservation without telling this contract. The shares spread such a cut
    /// over every commitment, in whatever order the commitments settle. A generation is the set of shares minted since
    /// the reservation was last emptied. A cut that empties the reservation leaves the current generation's shares
    /// worth nothing. The next commitment then starts a new generation, so those shares do not dilute it.
    mapping(address voter => Shares) private sharesOf;
    mapping(uint256 id => mapping(address voter => Share)) private shareOf;

    /// @notice `member` appealed hold `holdId` of `source` on `grounds` as appeal `id`, posting `bond`. Its weights
    /// are read at `snapshotBlock`, and its commit and reveal periods end at `commitEnds` and `revealEnds`.
    event Appealed(
        uint256 indexed id,
        address indexed source,
        uint256 indexed holdId,
        address member,
        Grounds grounds,
        uint256 bond,
        uint64 snapshotBlock,
        uint64 commitEnds,
        uint64 revealEnds
    );
    /// @notice `voter` committed to appeal `id` with `counted` weight, reserving `reserved` of its stake.
    event Committed(uint256 indexed id, address indexed voter, uint256 counted, uint256 reserved);
    /// @notice `voter` revealed `answer` in appeal `id` with `counted` weight.
    event Revealed(uint256 indexed id, address indexed voter, Answer answer, uint256 counted);
    /// @notice Appeal `id` ended as `status`, with each answer's revealed weight.
    event Resolved(uint256 indexed id, Status status, uint256 uphold, uint256 reject, uint256 revealed);
    /// @notice `voter`'s commitment in appeal `id` was settled, slashing `slashed` of its stake.
    event Settled(uint256 indexed id, address indexed voter, uint256 slashed);
    /// @notice `voter` claimed `monkey` of appeal `id`'s slashed MONKEY and `usdc` of its bond.
    event Claimed(uint256 indexed id, address indexed voter, uint256 monkey, uint256 usdc);
    /// @notice The member of upheld appeal `id` claimed its bond, `amount` of USDC, back.
    event BondReturned(uint256 indexed id, address indexed member, uint256 amount);
    /// @notice `payHouse` paid `amount` of USDC as house capital.
    event HousePaid(uint256 amount);
    /// @notice Hold `holdId` of `source` was burned with no appeal.
    event BurnedUnappealed(address indexed source, uint256 indexed holdId);

    error InvalidAppealPeriod(uint64 period);
    error WrongVault();
    error NotResolved(uint256 id);
    error AlreadySettled(uint256 id, address voter);
    error SlashFailed(uint256 id, address voter);
    error NothingToClaim(uint256 id, address voter);
    error InvalidGrounds();
    error NotDisputeContract(address source);
    error UnknownHold(address source, uint256 holdId);
    error HoldReleased(address source, uint256 holdId);
    error NotMember(address caller, address member);
    error AppealClosed(address source, uint256 holdId, uint256 closedAt);
    error AppealTooSoon(address source, uint256 holdId);
    error AlreadyAppealed(address source, uint256 holdId, uint256 id);
    error AppealOpen(address source, uint256 holdId, uint256 closesAt);
    error NoRegistry();
    /// @notice The registry follows vault `followed`, not this contract's vault. `Staking` accepts reservations only from
    /// the dispute contracts of the vault that the registry follows, so no staker could vote on an appeal here.
    error VaultNotFollowed(address followed);
    error BondAboveMax(uint256 bond, uint256 maxBond);
    error CommitClosed(uint256 id);
    error AlreadyCommitted(uint256 id, address voter);
    error NoWeight(uint256 id, address voter);
    error RevealNotOpen(uint256 id, uint64 commitEnds);
    error RevealClosed(uint256 id);
    error NotCommitted(uint256 id, address voter);
    error AlreadyRevealed(uint256 id, address voter);
    error CommitmentMismatch(uint256 id, address voter);
    error NotOpen(uint256 id);
    error RevealNotEnded(uint256 id, uint64 revealEnds);
    error NotPayee(uint256 id, address caller);
    error AlreadyClaimed(uint256 id, address caller);
    error InexactTransfer();

    /// @param vault_ The vault whose dispute contracts hold the shares.
    /// @param priceVote_ The vault's price vote. This contract reads its escrow and its vote terms from the price vote.
    /// The terms are the commit and reveal periods, the quorum and the losing voters' slash.
    /// @param appealPeriod_ The appeal period, from `MIN_APPEAL_PERIOD` to `MAX_APPEAL_PERIOD`.
    /// @dev Reverts `InvalidAppealPeriod` for a period outside its bounds, and `WrongVault` for a price vote over
    /// another vault.
    constructor(Vault vault_, PriceVote priceVote_, uint64 appealPeriod_) {
        if (appealPeriod_ < MIN_APPEAL_PERIOD || appealPeriod_ > MAX_APPEAL_PERIOD) {
            revert InvalidAppealPeriod(appealPeriod_);
        }
        if (priceVote_.vault() != vault_) revert WrongVault();
        PriceVote.Terms memory voting = priceVote_.terms();
        vault = vault_;
        escrow = priceVote_.escrow();
        usdc = vault_.usdc();
        appealPeriod = appealPeriod_;
        (commitPeriod, revealPeriod) = (voting.commit, voting.reveal);
        (quorumBps, slashBps) = (voting.quorumBps, voting.slashBps);
    }

    /// @notice Appeals hold `holdId` of dispute contract `source` on `grounds`, as the member whose self-bond it holds.
    /// The caller posts the escrow's current price bond, at most `maxBond`. This contract takes the bond from the
    /// caller in USDC. This contract records its own address on the hold through `BondHolds.appealHold`. No other
    /// appeal contract that the vault lists can then appeal the hold or burn it.
    /// @dev Reverts `InvalidGrounds` for no grounds, and `NotDisputeContract` for a source the vault does not list.
    /// Reverts `UnknownHold` for a hold that does not exist, `HoldReleased` for a released hold, and `NotMember` for a
    /// caller that is not the hold's member. Reverts `AppealTooSoon` in the second the hold was made, since that second
    /// may still be the hold's block. Reverts `AppealClosed` once the appeal period has passed, and `AlreadyAppealed`
    /// for a second appeal. Reverts `NoRegistry` while the vault has no registry. Reverts `VaultNotFollowed` while the
    /// registry follows another vault, for example after a move to a new vault. Reverts `BondAboveMax` when the price
    /// bond is above `maxBond`. The source reverts `NotDisputeContract` while the vault does not list this contract,
    /// and `AppealedElsewhere` when another contract opened the hold's appeal. Reverts `InexactTransfer` when this
    /// contract receives an amount other than the bond.
    function appeal(address source, uint256 holdId, Grounds grounds, uint256 maxBond) external returns (uint256 id) {
        if (grounds == Grounds.None) revert InvalidGrounds();
        BondHolds.Hold memory h = _openHold(source, holdId);
        if (msg.sender != h.member) revert NotMember(msg.sender, h.member);
        // A later second means a later block, so the weights read exclude the self-bond the hold's strike slashed.
        if (block.timestamp <= h.heldAt) revert AppealTooSoon(source, holdId);
        uint256 closesAt = uint256(h.heldAt) + appealPeriod;
        if (block.timestamp >= closesAt) revert AppealClosed(source, holdId, closesAt);
        uint256 earlier = appealOf[source][holdId];
        if (earlier != 0) revert AlreadyAppealed(source, holdId, earlier);
        OperatorRegistry registry = _registry();
        uint256 bond = escrow.bondOf(BondEscrow.Kind.Price);
        if (bond > maxBond) revert BondAboveMax(bond, maxBond);
        id = ++appealCount;
        appealOf[source][holdId] = id;
        BondHolds(source).appealHold(holdId);
        Appeal storage a = appeals[id];
        Staking staking = registry.staking();
        uint64 snapshot = uint64(_blockNumber() - 1);
        (a.source, a.holdId, a.member, a.grounds, a.status) = (source, holdId, h.member, grounds, Status.Open);
        (a.staking, a.snapshotBlock, a.bond) = (staking, snapshot, bond);
        a.commitEnds = uint64(block.timestamp) + commitPeriod;
        a.revealEnds = a.commitEnds + revealPeriod;
        a.totalWeight = staking.totalWeightAt(snapshot);
        emit Appealed(id, source, holdId, h.member, grounds, bond, snapshot, a.commitEnds, a.revealEnds);
        uint256 before = usdc.balanceOf(address(this));
        usdc.safeTransferFrom(msg.sender, address(this), bond);
        uint256 afterwards = usdc.balanceOf(address(this));
        if (afterwards < before || afterwards - before != bond) revert InexactTransfer();
    }

    /// @notice Commits the caller's hidden answer to appeal `id`, which `commitmentOf` hashes. It reserves `slashBps`
    /// of the caller's weight at the appeal's block, rounded up, from the stake that no other reservation holds. It
    /// counts the weight that the reservation covers, at most the caller's weight.
    /// @dev Reverts `CommitClosed` unless the appeal is open and its commit period has not ended, `AlreadyCommitted`
    /// for a second commitment, and `NoWeight` for a voter with no weight at the appeal's block or no stake free to
    /// reserve.
    function commit(uint256 id, bytes32 commitment) external {
        Appeal storage a = appeals[id];
        if (a.status != Status.Open || block.timestamp >= a.commitEnds) revert CommitClosed(id);
        Vote storage v = votes[id][msg.sender];
        if (v.counted != 0) revert AlreadyCommitted(id, msg.sender);
        Staking staking = a.staking;
        uint256 weight = staking.weightAt(msg.sender, a.snapshotBlock);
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

    /// @notice Reveals the caller's answer to appeal `id` and the salt its commitment hid it under, adding its counted
    /// weight to the answer's tally.
    /// @dev Reverts `RevealClosed` unless the appeal is open and its reveal period has not ended, `RevealNotOpen`
    /// before the commit period ends, `NotCommitted` for a voter with no commitment, `AlreadyRevealed` once revealed,
    /// and `CommitmentMismatch` for the answer `None` or an answer and salt the commitment does not hash.
    function reveal(uint256 id, Answer answer, bytes32 salt) external {
        Appeal storage a = appeals[id];
        if (a.status != Status.Open || block.timestamp >= a.revealEnds) revert RevealClosed(id);
        if (block.timestamp < a.commitEnds) revert RevealNotOpen(id, a.commitEnds);
        Vote storage v = votes[id][msg.sender];
        uint256 counted = v.counted;
        if (counted == 0) revert NotCommitted(id, msg.sender);
        if (v.answer != Answer.None) revert AlreadyRevealed(id, msg.sender);
        if (answer == Answer.None || commitmentOf(id, msg.sender, answer, salt) != v.commitment) {
            revert CommitmentMismatch(id, msg.sender);
        }
        v.answer = answer;
        if (answer == Answer.Uphold) a.uphold += counted;
        else a.reject += counted;
        a.revealed += counted;
        emit Revealed(id, msg.sender, answer, counted);
    }

    /// @notice Resolves appeal `id` once its reveal period has ended. Anyone may call it, once. An upheld appeal
    /// returns the held share to the member and leaves the bond for the member to claim. Any other outcome burns the
    /// held share. A rejected appeal leaves the bond to its rejecting voters to claim. An appeal without quorum owes
    /// the bond as house capital, which `payHouse` pays. Each commitment is then settled on its own (`settle`).
    /// @dev Reverts `NotOpen` unless the appeal is open, and `RevealNotEnded` before its reveal period ends.
    function resolve(uint256 id) external {
        Appeal storage a = appeals[id];
        if (a.status != Status.Open) revert NotOpen(id);
        if (block.timestamp < a.revealEnds) revert RevealNotEnded(id, a.revealEnds);
        uint256 revealed = a.revealed;
        bool quorum = revealed != 0 && revealed * BPS >= a.totalWeight * quorumBps;
        Status status = !quorum ? Status.NoQuorum : a.uphold * 2 > revealed ? Status.Upheld : Status.Rejected;
        a.status = status;
        emit Resolved(id, status, a.uphold, a.reject, revealed);
        if (status == Status.Upheld) {
            a.payoutWeight = a.uphold;
            BondHolds(a.source).releaseHold(a.holdId, a.member);
            return;
        }
        BondHolds(a.source).releaseHold(a.holdId, address(0));
        if (status == Status.Rejected) {
            a.payoutWeight = a.reject;
            return;
        }
        houseOwed += a.bond;
        // A payment that fails leaves the bond owed and the hold burned. Anyone may call `payHouse` again later.
        try this.payHouse() {} catch {}
    }

    /// @notice Pays `houseOwed` as house capital. Anyone may call it. Before the vault's exit starts, the USDC goes to
    /// the vault and is booked as surplus. A booking that fails is left to anyone's later `Vault.bookSurplus`. From the
    /// exit's start, the vault takes no deposits. The USDC then goes to the vault's governance, which
    /// `Vault.releaseHouseRemainder` sends the house's remainder to.
    /// @dev Does nothing when nothing is owed. Reverts `InexactTransfer` when the transfer moves another amount than is
    /// owed.
    function payHouse() external {
        uint256 amount = houseOwed;
        if (amount == 0) return;
        houseOwed = 0;
        emit HousePaid(amount);
        if (vault.exitStartedAt() != 0) {
            _send(address(vault.governance()), amount);
            return;
        }
        _send(address(vault), amount);
        try vault.bookSurplus() {} catch {}
    }

    /// @notice Burns hold `holdId` of dispute contract `source` once its appeal period has passed with no appeal.
    /// Anyone may call it.
    /// @dev Reverts `NotDisputeContract`, `UnknownHold` and `HoldReleased` as `appeal` does, `AlreadyAppealed` for an
    /// appealed hold, and `AppealOpen` before the appeal period has passed. The source reverts `AppealedElsewhere` for
    /// a hold whose appeal another contract opened.
    function burnUnappealed(address source, uint256 holdId) external {
        BondHolds.Hold memory h = _openHold(source, holdId);
        uint256 earlier = appealOf[source][holdId];
        if (earlier != 0) revert AlreadyAppealed(source, holdId, earlier);
        uint256 closesAt = uint256(h.heldAt) + appealPeriod;
        if (block.timestamp < closesAt) revert AppealOpen(source, holdId, closesAt);
        emit BurnedUnappealed(source, holdId);
        BondHolds(source).releaseHold(holdId, address(0));
    }

    /// @notice Pays the member of upheld appeal `id` its bond back, once. Anyone may call it, and the USDC always goes
    /// to the member.
    /// @dev Reverts `NotResolved` unless the appeal was upheld, `AlreadyClaimed` once paid, and `InexactTransfer` when
    /// the transfer moves another amount than the bond.
    function claimBond(uint256 id) external {
        Appeal storage a = appeals[id];
        if (a.status != Status.Upheld) revert NotResolved(id);
        if (a.bondClaimed) revert AlreadyClaimed(id, a.member);
        a.bondClaimed = true;
        emit BondReturned(id, a.member, a.bond);
        _send(a.member, a.bond);
    }

    /// @notice Settles `voter`'s commitment in appeal `id` once the appeal is resolved. A voter on the losing side
    /// loses `slashBps` of its counted weight, and one that never revealed loses `UNREVEALED_SLASH_BPS`. The rest of
    /// its reservation is released. Anyone may call it, once for each voter. The staking contract rejects a slash once
    /// the registry follows another vault, and a rejected slash slashes nothing.
    /// @dev Reverts `NotResolved` before the appeal resolves, `NotCommitted` for a voter with no commitment,
    /// `AlreadySettled` once settled, and `SlashFailed` for a slash that failed with no reason.
    function settle(uint256 id, address voter) external {
        Appeal storage a = appeals[id];
        _requireResolved(id, a);
        Vote storage v = votes[id][voter];
        if (v.counted == 0) revert NotCommitted(id, voter);
        if (v.settled) revert AlreadySettled(id, voter);
        _settle(id, a, voter, v);
    }

    /// @notice Pays the caller its share of appeal `id` as one of the voters on the winning side. Those are the voters
    /// that upheld an upheld appeal, and those that rejected a rejected one. A vote without quorum pays no voter. The
    /// caller takes its share of the MONKEY slashed so far, by counted weight, less what it took before, so it may
    /// claim again as losers settle. A voter that rejected a rejected appeal also takes its share of the bond, once.
    /// The caller is settled first.
    /// @dev Reverts `NotResolved` before the appeal resolves, `NotPayee` for a caller that the outcome does not pay,
    /// `NothingToClaim` when its share has nothing new, and `InexactTransfer` when a USDC transfer moves another
    /// amount.
    function claim(uint256 id) external {
        Appeal storage a = appeals[id];
        _requireResolved(id, a);
        Vote storage v = votes[id][msg.sender];
        if (!_pays(a, v.answer)) revert NotPayee(id, msg.sender);
        if (!v.settled) _settle(id, a, msg.sender, v);
        (uint256 counted, uint256 weight) = (v.counted, a.payoutWeight);
        uint256 monkey = Math.mulDiv(a.pool, counted, weight) - v.claimedMonkey;
        uint256 bond = a.status == Status.Rejected ? a.bond : 0;
        uint256 paid = Math.mulDiv(bond, counted, weight) - v.claimedUsdc;
        if (monkey == 0 && paid == 0) revert NothingToClaim(id, msg.sender);
        v.claimedMonkey += monkey;
        v.claimedUsdc += paid;
        emit Claimed(id, msg.sender, monkey, paid);
        _send(msg.sender, paid);
        if (monkey != 0) a.staking.monkey().safeTransfer(msg.sender, monkey);
    }

    /// @notice Returns appeal `id`.
    function appealDetails(uint256 id) external view returns (Appeal memory) {
        return appeals[id];
    }

    /// @notice Returns `voter`'s vote in appeal `id`.
    function voteOf(uint256 id, address voter) external view returns (Vote memory) {
        return votes[id][voter];
    }

    /// @notice Returns this contract's terms.
    function terms() external view returns (Terms memory) {
        return Terms(appealPeriod, commitPeriod, revealPeriod, quorumBps, slashBps);
    }

    /// @notice Returns the commitment that hides `answer` under `salt` for `voter` in appeal `id`.
    function commitmentOf(uint256 id, address voter, Answer answer, bytes32 salt) public view returns (bytes32) {
        return keccak256(abi.encode(block.chainid, address(this), id, voter, answer, salt));
    }

    /// @dev Settles `voter`'s commitment `v` in appeal `id`. It slashes what the voter loses for its side or its
    /// silence into the appeal's pool. The slash is at most what is left of the commitment's reservation, since a
    /// self-bond slash may have cut the reservation. It then releases the rest of the reservation.
    function _settle(uint256 id, Appeal storage a, address voter, Vote storage v) private {
        v.settled = true;
        Staking staking = a.staking;
        // Rounding can lift the shares' worth a little above what this commitment reserved. The settlement slashes and
        // releases the whole worth, not only what the commitment reserved.
        uint256 held = _burnShares(id, voter, staking.reservations(address(this), voter));
        uint256 due = Math.min(held, v.counted * _slashBpsOf(a, v.answer) / BPS);
        uint256 slashed;
        if (due != 0) {
            try staking.slash(voter, due, address(this)) {
                slashed = due;
                a.pool += due;
            } catch (bytes memory reason) {
                if (reason.length == 0) revert SlashFailed(id, voter);
            }
        }
        v.slashed = slashed;
        if (held > slashed) staking.release(voter, held - slashed);
        emit Settled(id, voter, slashed);
    }

    /// @dev Mints the shares of `voter`'s commitment in appeal `id`. The commitment raised the reservation from
    /// `before` by `reserved`. It mints as many shares as `reserved` is worth at the current generation's share value.
    /// In a generation with no shares yet, it mints `reserved` shares.
    function _mintShares(uint256 id, address voter, uint256 before, uint256 reserved) private {
        Shares storage shares = sharesOf[voter];
        uint256 total = shares.total;
        if (before == 0 && total != 0) {
            // A cut emptied the reservation. The older shares are worth nothing, and stay out of the new generation.
            ++shares.generation;
            total = 0;
        }
        uint256 minted = total == 0 ? reserved : Math.mulDiv(reserved, total, before);
        shares.total = total + minted;
        shareOf[id][voter] = Share(minted, shares.generation);
    }

    /// @dev Burns `voter`'s shares in appeal `id`. Returns the part of the reservation they hold, where `held` is the
    /// whole reservation.
    function _burnShares(uint256 id, address voter, uint256 held) private returns (uint256) {
        Share memory share = shareOf[id][voter];
        Shares storage shares = sharesOf[voter];
        uint256 total = shares.total;
        if (share.generation != shares.generation || total == 0) return 0;
        shares.total = total - share.amount;
        return Math.mulDiv(share.amount, held, total);
    }

    /// @dev The share of its counted weight that a voter whose answer was `answer` loses in resolved appeal `a`. It is
    /// `slashBps` on the losing side, `UNREVEALED_SLASH_BPS` unrevealed, and nothing otherwise.
    function _slashBpsOf(Appeal storage a, Answer answer) private view returns (uint256) {
        if (answer == Answer.None) return UNREVEALED_SLASH_BPS;
        Status status = a.status;
        if (status == Status.Upheld && answer == Answer.Reject) return slashBps;
        if (status == Status.Rejected && answer == Answer.Uphold) return slashBps;
        return 0;
    }

    /// @dev Whether resolved appeal `a` pays a voter whose answer was `answer`.
    function _pays(Appeal storage a, Answer answer) private view returns (bool) {
        Status status = a.status;
        if (status == Status.Upheld) return answer == Answer.Uphold;
        if (status == Status.Rejected) return answer == Answer.Reject;
        return false;
    }

    /// @dev Reverts `NotResolved` unless appeal `id` is resolved.
    function _requireResolved(uint256 id, Appeal storage a) private view {
        Status status = a.status;
        if (status == Status.None || status == Status.Open) revert NotResolved(id);
    }

    /// @dev Returns the vault's registry. Reverts `NoRegistry` while the vault has none. Reverts `VaultNotFollowed` while
    /// the registry follows another vault. While it does, `Staking` rejects every commitment to an appeal here. The
    /// appeal would then end without quorum, and the appealing member would lose its bond.
    function _registry() private view returns (OperatorRegistry registry) {
        registry = vault.registry();
        if (address(registry) == address(0)) revert NoRegistry();
        address followed = address(registry.vault());
        if (followed != address(vault)) revert VaultNotFollowed(followed);
    }

    /// @dev Returns hold `holdId` of `source` once the vault lists `source`, the hold exists and it is not released.
    function _openHold(address source, uint256 holdId) private view returns (BondHolds.Hold memory h) {
        if (!vault.isDisputeContract(source)) revert NotDisputeContract(source);
        h = BondHolds(source).holdOf(holdId);
        if (h.member == address(0)) revert UnknownHold(source, holdId);
        if (h.released) revert HoldReleased(source, holdId);
    }

    /// @dev Sends `amount` of USDC to `to`, nothing when it is zero. Reverts `InexactTransfer` unless this contract's
    /// balance falls by `amount` and `to`'s rises by it.
    function _send(address to, uint256 amount) private {
        if (amount == 0) return;
        (uint256 ownBefore, uint256 toBefore) = (usdc.balanceOf(address(this)), usdc.balanceOf(to));
        usdc.safeTransfer(to, amount);
        (uint256 ownAfter, uint256 toAfter) = (usdc.balanceOf(address(this)), usdc.balanceOf(to));
        if (
            ownAfter > ownBefore || ownBefore - ownAfter != amount || toAfter < toBefore || toAfter - toBefore != amount
        ) {
            revert InexactTransfer();
        }
    }

    /// @dev The number of the block this call runs in, by the clock `Staking` keys its history by:
    /// `ArbSys.arbBlockNumber` on Arbitrum, else `block.number`.
    function _blockNumber() private view returns (uint256) {
        (bool ok, bytes memory answer) = address(ARB_SYS).staticcall(abi.encodeCall(ArbSys.arbBlockNumber, ()));
        return ok && answer.length == 32 ? abi.decode(answer, (uint256)) : block.number;
    }
}
