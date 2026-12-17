// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";
import {Math} from "@openzeppelin-contracts/utils/math/Math.sol";
import {ReentrancyGuardTransient} from "@openzeppelin-contracts/utils/ReentrancyGuardTransient.sol";

import {IDisputeContracts} from "./Staking.sol";

/// @title BondEscrow
/// @notice Holds the USDC bonds that challenges post and pays each dispute's winners from the bond it forfeits. Only a
/// dispute contract of the vault this escrow was deployed for (`isDisputeContract`) posts a bond, and only the dispute
/// contract that posted a bond settles it and pays from it, so one dispute's funds never pay another.
/// @notice A settled bond is returned to its payer when the challenge won, forfeited whole when it lost, and when it
/// was inconclusive forfeited by `inconclusiveForfeitBps`, rounded up, with the rest returned. The dispute contract
/// then pays the forfeited part to the dispute's winners (`pay`), up to what the bond forfeited. A return or a payment
/// is credited to its recipient, which anyone may then pay out (`claim`).
/// @notice Each dispute kind's bond is its base bond times a multiplier, protocol-wide, of at most `maxMultiple`. A
/// challenge posts the bond in force when it opens. When it is lost or inconclusive, the multiplier becomes twice the
/// one its bond was posted at, unless the multiplier in force is already higher, and its halving period restarts; the
/// multiplier halves after each `halvingPeriod` with no lost or inconclusive challenge. Each doubling therefore takes
/// a loss of the bond at the level below it, and challenges open at once raise it once, not once each. The dispute
/// contracts read the bond here (`bondOf`) and keep no counter of their own.
/// @notice A dispute's winners are paid only from what that dispute slashed: its losing bond here, and the stake a
/// dispute contract slashes through `Staking`, which pays the MONKEY to the recipient it names and never passes here.
/// @dev Not upgradeable, with no admin: it holds the bonds of open challenges, the forfeits their dispute contracts
/// have not yet paid out, and the returns and payments not yet claimed, and nothing moves them but the rules above. The
/// vault is asked only at each post, so a contract the vault adds later posts, and a vault that does not answer
/// `isDisputeContract` with true, as before it is deployed, names no one. Settling and paying need only the bond's own
/// dispute contract, whatever the vault answers later. Transfers must move exactly the amount asked, so a token that
/// charges a fee is refused.
contract BondEscrow is ReentrancyGuardTransient {
    using SafeERC20 for IERC20;

    /// @notice The kinds of dispute a bond is posted for, each with its own base bond and multiplier.
    enum Kind {
        Availability,
        Price,
        Replay
    }

    /// @notice How a challenge ended: `Won` returns its bond, `Lost` forfeits it whole, `Inconclusive` forfeits its
    /// share and returns the rest.
    enum Outcome {
        Won,
        Lost,
        Inconclusive
    }

    enum Status {
        None,
        Open,
        Settled
    }

    /// @notice A posted bond: the dispute contract that posted it, its kind and state, its kind's doublings when it was
    /// posted, who paid it, what it holds, and once settled, the part it forfeited that its dispute contract has not
    /// yet paid out.
    struct Bond {
        address holder;
        Kind kind;
        Status status;
        uint8 doublings;
        address payer;
        uint256 amount;
        uint256 unpaid;
    }

    /// @dev Each kind's multiplier as doublings, and the time of the lost or inconclusive challenge that last raised
    /// it, from which it halves back.
    struct Multiplier {
        uint8 doublings;
        uint64 raisedAt;
    }

    uint256 public constant BPS = 10_000;
    /// @notice The most doublings any escrow's multiplier may be given, which keeps every bond in range.
    uint256 public constant MAX_DOUBLINGS = 64;

    /// @notice The token bonds are posted in: USDC.
    IERC20 public immutable usdc;
    /// @notice The vault whose dispute contracts post bonds.
    address public immutable vault;
    /// @notice The share of an inconclusive challenge's bond it forfeits, in basis points.
    uint256 public immutable inconclusiveForfeitBps;
    /// @notice The most a kind's multiplier reaches, a power of two.
    uint256 public immutable maxMultiple;
    /// @notice How long a kind's multiplier waits with no lost or inconclusive challenge before it halves, in seconds.
    uint256 public immutable halvingPeriod;
    uint256 private immutable maxDoublings;
    uint256 private immutable availabilityBond;
    uint256 private immutable priceBond;
    uint256 private immutable replayBond;

    /// @notice The bonds posted so far; ids run from 1.
    uint256 public bondCount;
    mapping(uint256 id => Bond) public bonds;
    /// @notice USDC base units returned or paid to each recipient and not yet claimed.
    mapping(address recipient => uint256 amount) public claimable;
    mapping(Kind kind => Multiplier) private multipliers;

    /// @notice Dispute contract `holder` posted bond `id` of `amount` USDC base units, paid by `payer`, for a challenge
    /// of `kind`.
    event BondPosted(uint256 indexed id, address indexed holder, Kind indexed kind, address payer, uint256 amount);
    /// @notice Bond `id` settled as `outcome`: `returned` credited to its payer and `forfeited` left for its dispute
    /// contract to pay out.
    event BondSettled(uint256 indexed id, Outcome outcome, uint256 returned, uint256 forfeited);
    /// @notice `amount` of bond `id`'s forfeit credited to `recipient`.
    event BondPaid(uint256 indexed id, address indexed recipient, uint256 amount);
    /// @notice A lost or inconclusive challenge set `kind`'s multiplier to `multiplier` from now, so its bond is now
    /// `bond`, until it halves after `halvingPeriod` with no other.
    event MultiplierSet(Kind indexed kind, uint256 multiplier, uint256 bond);
    /// @notice `amount` paid out to `recipient`.
    event Claimed(address indexed recipient, uint256 amount);

    error ZeroAddress();
    error InvalidBond(Kind kind, uint256 bond);
    error InvalidForfeit(uint256 bps);
    error InvalidMaxMultiple(uint256 multiple);
    error InvalidHalvingPeriod(uint256 period);
    error NotDisputeContract(address caller);
    error InvalidPayer(address payer);
    error NotHolder(uint256 id, address caller);
    error NotOpen(uint256 id);
    error NotSettled(uint256 id);
    error InvalidRecipient(address recipient);
    error InsufficientForfeit(uint256 unpaid, uint256 amount);
    error NothingToClaim(address recipient);
    error InexactTransfer();

    /// @param usdc_ The vault's USDC.
    /// @param vault_ The vault whose dispute contracts post bonds; it may be deployed later, and until it answers
    /// `isDisputeContract` with true nothing posts.
    /// @param availabilityBond_ The availability challenge's base bond, in USDC base units.
    /// @param priceBond_ The price challenge's base bond, in USDC base units.
    /// @param replayBond_ The replay challenge's base bond, in USDC base units.
    /// @param inconclusiveForfeitBps_ The share of an inconclusive challenge's bond it forfeits, from 1 to `BPS`.
    /// @param maxMultiple_ The most a kind's multiplier reaches: a power of two from 2 to 2^`MAX_DOUBLINGS`.
    /// @param halvingPeriod_ How long a kind's multiplier waits with no lost or inconclusive challenge before it
    /// halves, in seconds, at least one.
    constructor(
        IERC20 usdc_,
        address vault_,
        uint256 availabilityBond_,
        uint256 priceBond_,
        uint256 replayBond_,
        uint256 inconclusiveForfeitBps_,
        uint256 maxMultiple_,
        uint256 halvingPeriod_
    ) {
        if (address(usdc_).code.length == 0 || vault_ == address(0)) revert ZeroAddress();
        if (maxMultiple_ < 2 || maxMultiple_ > 1 << MAX_DOUBLINGS || (maxMultiple_ & (maxMultiple_ - 1)) != 0) {
            revert InvalidMaxMultiple(maxMultiple_);
        }
        uint256 maxDoublings_ = Math.log2(maxMultiple_);
        _checkBond(Kind.Availability, availabilityBond_, maxDoublings_);
        _checkBond(Kind.Price, priceBond_, maxDoublings_);
        _checkBond(Kind.Replay, replayBond_, maxDoublings_);
        if (inconclusiveForfeitBps_ == 0 || inconclusiveForfeitBps_ > BPS) {
            revert InvalidForfeit(inconclusiveForfeitBps_);
        }
        if (halvingPeriod_ == 0) revert InvalidHalvingPeriod(halvingPeriod_);
        usdc = usdc_;
        vault = vault_;
        availabilityBond = availabilityBond_;
        priceBond = priceBond_;
        replayBond = replayBond_;
        inconclusiveForfeitBps = inconclusiveForfeitBps_;
        maxMultiple = maxMultiple_;
        maxDoublings = maxDoublings_;
        halvingPeriod = halvingPeriod_;
    }

    /// @notice Takes `kind`'s bond in force from the calling dispute contract, which must have approved this contract
    /// for it, for a challenge it opens on behalf of `payer`, the challenger that paid it and to whom it returns. The
    /// dispute contract takes the bond from the challenger first, so a challenger's approval is open only to the
    /// dispute contract it challenges through. Only a dispute contract of the vault may call it.
    /// @return id The bond's id, which the caller settles.
    /// @return amount What the bond holds, in USDC base units.
    function post(Kind kind, address payer) external nonReentrant returns (uint256 id, uint256 amount) {
        if (!_isDisputeContract(msg.sender)) revert NotDisputeContract(msg.sender);
        if (payer == address(0) || payer == address(this)) revert InvalidPayer(payer);
        uint256 doublings = _doublings(kind);
        amount = baseBond(kind) << doublings;
        id = ++bondCount;
        bonds[id] = Bond({
            holder: msg.sender,
            kind: kind,
            status: Status.Open,
            doublings: uint8(doublings),
            payer: payer,
            amount: amount,
            unpaid: 0
        });
        emit BondPosted(id, msg.sender, kind, payer, amount);
        uint256 before = usdc.balanceOf(address(this));
        usdc.safeTransferFrom(msg.sender, address(this), amount);
        uint256 afterwards = usdc.balanceOf(address(this));
        if (afterwards < before || afterwards - before != amount) revert InexactTransfer();
    }

    /// @notice Settles bond `id` by its challenge's `outcome`: returns it, forfeits it, or forfeits the inconclusive
    /// share and returns the rest. A lost or inconclusive challenge sets its kind's multiplier to twice the one the
    /// bond was posted at, unless the multiplier in force is already higher, and restarts its halving period. Only the
    /// dispute contract that posted the bond may call it, once.
    /// @return forfeited What the bond forfeited, for the caller to pay out with `pay`.
    function settle(uint256 id, Outcome outcome) external returns (uint256 forfeited) {
        Bond storage bond = _held(id);
        if (bond.status != Status.Open) revert NotOpen(id);
        uint256 amount = bond.amount;
        if (outcome == Outcome.Lost) {
            forfeited = amount;
        } else if (outcome == Outcome.Inconclusive) {
            forfeited = Math.mulDiv(amount, inconclusiveForfeitBps, BPS, Math.Rounding.Ceil);
        }
        bond.status = Status.Settled;
        bond.unpaid = forfeited;
        uint256 returned = amount - forfeited;
        if (returned != 0) claimable[bond.payer] += returned;
        emit BondSettled(id, outcome, returned, forfeited);
        if (outcome != Outcome.Won) _raise(bond.kind, bond.doublings);
    }

    /// @notice Credits `amount` of settled bond `id`'s forfeit to `recipient`, one of the dispute's winners. Only the
    /// dispute contract that posted the bond may call it, and never for more than the forfeit it has not paid out.
    function pay(uint256 id, address recipient, uint256 amount) external {
        Bond storage bond = _held(id);
        if (bond.status != Status.Settled) revert NotSettled(id);
        if (recipient == address(0) || recipient == address(this)) revert InvalidRecipient(recipient);
        uint256 unpaid = bond.unpaid;
        if (amount == 0 || amount > unpaid) revert InsufficientForfeit(unpaid, amount);
        bond.unpaid = unpaid - amount;
        claimable[recipient] += amount;
        emit BondPaid(id, recipient, amount);
    }

    /// @notice Pays `recipient` everything returned or paid to it. Anyone may call it; the USDC always goes to
    /// `recipient`.
    /// @return amount What it paid, in USDC base units.
    function claim(address recipient) external nonReentrant returns (uint256 amount) {
        amount = claimable[recipient];
        if (amount == 0) revert NothingToClaim(recipient);
        claimable[recipient] = 0;
        emit Claimed(recipient, amount);
        uint256 escrowBefore = usdc.balanceOf(address(this));
        uint256 recipientBefore = usdc.balanceOf(recipient);
        usdc.safeTransfer(recipient, amount);
        uint256 escrowAfter = usdc.balanceOf(address(this));
        uint256 recipientAfter = usdc.balanceOf(recipient);
        if (
            escrowAfter > escrowBefore || escrowBefore - escrowAfter != amount || recipientAfter < recipientBefore
                || recipientAfter - recipientBefore != amount
        ) revert InexactTransfer();
    }

    /// @notice `kind`'s bond in force: its base bond times its multiplier, in USDC base units.
    function bondOf(Kind kind) public view returns (uint256) {
        return baseBond(kind) << _doublings(kind);
    }

    /// @notice `kind`'s multiplier in force: the one its last lost or inconclusive challenge set, halved for each whole
    /// `halvingPeriod` since.
    function multiplierOf(Kind kind) external view returns (uint256) {
        return 1 << _doublings(kind);
    }

    /// @notice `kind`'s base bond, in USDC base units.
    function baseBond(Kind kind) public view returns (uint256) {
        if (kind == Kind.Availability) return availabilityBond;
        if (kind == Kind.Price) return priceBond;
        return replayBond;
    }

    /// @dev Bond `id`, reverting unless the caller is the dispute contract that posted it.
    function _held(uint256 id) private view returns (Bond storage bond) {
        bond = bonds[id];
        if (bond.holder != msg.sender) revert NotHolder(id, msg.sender);
    }

    /// @dev Sets `kind`'s doublings to one more than `posted`, those its lost or inconclusive bond was posted at, up to
    /// `maxDoublings`, or keeps the doublings in force when they are higher, since that loss funded no higher bond;
    /// either way the halving period restarts from now.
    function _raise(Kind kind, uint256 posted) private {
        uint256 doublings = Math.max(Math.min(posted + 1, maxDoublings), _doublings(kind));
        multipliers[kind] = Multiplier({doublings: uint8(doublings), raisedAt: uint64(block.timestamp)});
        emit MultiplierSet(kind, 1 << doublings, baseBond(kind) << doublings);
    }

    /// @dev `kind`'s doublings in force: those set by its last loss, less one for each whole `halvingPeriod` since.
    function _doublings(Kind kind) private view returns (uint256) {
        Multiplier memory multiplier = multipliers[kind];
        uint256 halvings = (block.timestamp - multiplier.raisedAt) / halvingPeriod;
        return halvings >= multiplier.doublings ? 0 : multiplier.doublings - halvings;
    }

    /// @dev Whether the vault names `account` as one of its dispute contracts. Any failure, a vault that does not
    /// answer, has no code or answers anything but true, is no.
    function _isDisputeContract(address account) private view returns (bool) {
        (bool ok, bytes memory answer) =
            vault.staticcall(abi.encodeCall(IDisputeContracts.isDisputeContract, (account)));
        return ok && answer.length == 32 && uint256(bytes32(answer)) == 1;
    }

    /// @dev Reverts for a base bond of zero, or one whose largest multiple, `doublings` doublings up, would not fit.
    function _checkBond(Kind kind, uint256 bond, uint256 doublings) private pure {
        if (bond == 0 || bond > type(uint256).max >> doublings) revert InvalidBond(kind, bond);
    }
}
