// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";
import {Math} from "@openzeppelin-contracts/utils/math/Math.sol";
import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {Availability} from "./Availability.sol";
import {BondEscrow} from "./BondEscrow.sol";
import {BondHoldStore} from "./BondHolds.sol";
import {CheckpointHolds} from "./CheckpointHolds.sol";
import {CheckpointStore} from "./CheckpointStore.sol";
import {LogHeads} from "./LogHeads.sol";
import {OperatorRegistry} from "./OperatorRegistry.sol";
import {OperatorSchedule} from "./OperatorSchedule.sol";
import {PqCheck} from "./PqVerifier.sol";
import {Staking} from "./Staking.sol";
import {Vault} from "./Vault.sol";

/// @title ReplayDisputeState
/// @notice What `ReplayDispute` and the extension it delegates its rarer calls to share: the challenges, the games and
/// the payments the game holds, in one storage layout, the terms both are deployed with, and the endings both reach.
/// See `ReplayDispute` for the rules.
abstract contract ReplayDisputeState is BondHoldStore {
    using SafeERC20 for IERC20;

    /// @notice A claim: a state root and, between commands, the command prefix after them; inside a command, the
    /// continuation's hash, or at the command's top step HALT's digest d.
    struct Claim {
        bytes32 root;
        bytes32 second;
    }

    /// @notice What the defender posts with I once one command is left.
    struct Opening {
        bytes32 inputRoot;
        uint64 inputLength;
        uint64 stamp;
        bytes seal;
        bytes32 halt;
    }

    enum Status {
        None,
        Open,
        Struck,
        Lost,
        Inconclusive,
        Closed
    }

    enum Stage {
        None,
        Commands,
        Opening,
        Steps,
        Lists,
        Proving,
        Over
    }

    enum Outcome {
        None,
        ChallengerWon,
        DefenderWon,
        Inconclusive,
        BothLost,
        Closed
    }

    /// @notice A challenge: who bonded it, the checkpoint at `seq` as posted at `postedAt` under signer epoch `epoch`,
    /// turn `turn` and `position`, with root `root` and prefix `prefix`; when it opened; its defences by slot, a bit
    /// each, and those still playing; the release whose guest proves its steps, the vault's current one when the
    /// checkpoint was posted; the escrow bond; the agreed point `start` with its claim `origin`, and the challenger's
    /// claim at the checkpoint; and whether a game ended inconclusive.
    struct Challenge {
        address challenger;
        uint64 seq;
        Status status;
        uint8 defences;
        uint8 live;
        bool inconclusive;
        uint64 postedAt;
        uint64 openedAt;
        uint64 epoch;
        uint64 turn;
        uint16 position;
        uint64 start;
        bytes32 release;
        bytes32 root;
        bytes32 prefix;
        uint256 bond;
        Claim origin;
        Claim claim;
    }

    /// @notice A defence's game: its defender and stage, whose move it is and by when, the interval `lo` to `hi` with the
    /// agreed claim at `lo` and each side's at `hi`, the defender's pending claims' hash, and once one command is left,
    /// its I, seal length, stamp, the prefixes around it and the lists, then the publication asked for and proving.
    struct Game {
        address defender;
        Stage stage;
        Outcome outcome;
        bool challengerToMove;
        bool suspended;
        bool requested;
        bool atTop;
        bool challengerHalted;
        bool defenderListed;
        bool challengerListed;
        uint64 lo;
        uint64 hi;
        uint64 due;
        uint64 remaining;
        uint64 stamp;
        uint64 inputLength;
        uint64 provingFrom;
        uint64 commandSeq;
        uint32 sealLength;
        bytes32 posted;
        Claim agreed;
        Claim defenderClaim;
        Claim challengerClaim;
        bytes32 inputRoot;
        bytes32 inputSeal;
        bytes32 prefixBefore;
        bytes32 defenderPrefix;
        bytes32 defenderList;
        bytes32 challengerList;
        uint256 bond;
        uint256 request;
        address requester;
        uint256 deposit;
    }

    /// @notice The defences a challenge takes besides the reserved one.
    uint256 public constant OPEN_DEFENCES = 3;
    /// @notice The gas that a strike keeps for the promotion that it asks for after it paused the vault. `FaultProof` and
    /// `Availability` keep the same. At the member limit, the promotion takes about 8.9M gas. The reserve leaves room to
    /// spare, so a caller's gas estimate cannot let the strike land with its promotion starved.
    uint256 public constant PROMOTION_GAS = 10_000_000;
    /// @notice The most rounds of 16 a command's micro-steps may take: 16^15 steps.
    uint8 public constant MAX_HORIZON_LEVELS = 15;
    uint256 internal constant BPS = 10_000;
    /// @dev The slot of the reserved defence; the open ones follow it.
    uint256 internal constant RESERVED = 0;
    uint256 internal constant SLOTS = 4;

    /// @notice The vault whose checkpoints are challenged.
    Vault public immutable vault;
    CheckpointStore public immutable store;
    CheckpointHolds public immutable holds;
    BondEscrow public immutable escrow;
    Availability public immutable availability;
    IERC20 public immutable usdc;
    /// @notice The state root before a log's first command: an empty engine's.
    bytes32 public immutable genesisRoot;
    /// @notice Seconds each move has from the move before it, and the defences from the challenge.
    uint64 public immutable moveTime;
    /// @notice Seconds from proving's opening within which a verification session may open.
    uint64 public immutable proofWindow;
    /// @notice Seconds a session has from its opening to decide.
    uint64 public immutable sessionTime;
    /// @notice The most a side's list may weigh once closed over account families: 150 at launch, the zkvm-replay
    /// study's N, the addresses a step's proof has room for within its budget (`research/zkvm-replay/README.md`).
    uint64 public immutable maxListWeight;
    /// @notice The share of each slashed self-bond that is held for the member's appeal and burned unless the appeal
    /// is upheld, in basis points. It is the availability contract's share, from 1 to 9,999.
    uint16 public immutable bondBurnBps;

    /// @notice A command's micro-steps take `16^horizonLevels` steps at most, 8 at launch: 2^32, the engine's horizon.
    uint8 public horizonLevels;
    /// @notice The challenges opened so far; ids run from 1.
    uint256 public challengeCount;
    /// @notice USDC base units the game holds for each recipient, paid out by `claim`.
    mapping(address recipient => uint256 amount) public claimable;
    mapping(uint256 id => Challenge) internal challenges;
    /// @dev Each defence's game, by `gameOf(challenge, slot)`.
    mapping(uint256 game => Game) internal games;
    /// @dev Whether each Availability request's publisher has been paid its gas.
    mapping(uint256 request => bool) internal publisherPaid;
    /// @notice The due time of the move in which each reserved defence last changed hands, zero while it never has.
    /// Each move changes hands once at most, and each authorization of a hand-over names it.
    mapping(uint256 game => uint64) public takenOverAt;

    event Challenged(uint256 indexed id, uint64 indexed seq, address indexed challenger, Claim claim, uint256 bond);
    event Defended(uint256 indexed id, uint256 indexed game, address indexed defender, uint256 bond);
    /// @notice The reserved defence `game` changed hands from `from` to `to`, zero `from` for an empty slot it opened.
    event TakenOver(uint256 indexed game, address indexed from, address indexed to);
    /// @notice The defender of `game` posted `claims` between points `lo` and `hi`.
    event ClaimsPosted(uint256 indexed game, uint64 lo, uint64 hi, Claim[] claims);
    /// @notice The challenger of `game` answered with `claims`; the game goes on between `lo` and `hi`.
    event Narrowed(uint256 indexed game, uint64 lo, uint64 hi, Claim[] claims);
    /// @notice The defender of `game` posted I for the command at `seq` with its stamp, seal and HALT's digest.
    event InputPosted(
        uint256 indexed game, uint64 seq, bytes32 inputRoot, uint64 inputLength, uint64 stamp, bytes seal, bytes32 halt
    );
    /// @notice The challenger of `game` named HALT's digest `halt` for the command.
    event HaltNamed(uint256 indexed game, bytes32 halt);
    event Listed(uint256 indexed game, address indexed side, bytes entries);
    /// @notice `requester` asked for `game`'s command to be published as Availability request `request`.
    event PublicationRequested(uint256 indexed game, address indexed requester, uint256 request, uint256 deposit);
    /// @notice `game`'s clocks resumed, its move due at `due`.
    event Resumed(uint256 indexed game, uint64 due);
    event GameEnded(uint256 indexed game, Outcome outcome);
    /// @notice Challenge `id` ended `status`; `member`, the member the checkpoint names, lost `slashed` of its self-bond
    /// when it was struck. `bondBurnBps` of `slashed` was held for the member's appeal, and the rest was paid to the
    /// challenger.
    event ChallengeEnded(uint256 indexed id, Status status, address member, uint256 slashed);
    event HorizonRaised(uint8 levels);
    event Claimed(address indexed recipient, uint256 amount);

    error InvalidTerms();
    error WrongVault();
    error NotGovernance();
    error NotChallengeable(uint64 seq);
    /// @notice The posting the vault holds at `seq` is not the one the caller named.
    error PostingChanged(uint64 seq);
    /// @notice Challenge `id` does not hold the posting the caller named.
    error NotTheChallenge(uint256 id);
    /// @notice The bond or deposit is above the most that the caller pays. `bond` is the bond or deposit and `maxBond` is
    /// the caller's maximum, both in USDC base units.
    error BondAboveMax(uint256 bond, uint256 maxBond);
    error SameClaim();
    error NotOpen(uint256 id);
    error DefencesClosed(uint256 id);
    error SlotTaken(uint256 id, uint256 slot);
    error NotAuthorized();
    error NotReserved(uint256 game);
    error NotStalled(uint256 game);
    error NotYourMove(uint256 game);
    error WrongStage(uint256 game, Stage stage);
    error MoveDue(uint256 game, uint64 due);
    error MoveNotDue(uint256 game, uint64 due);
    error Suspended(uint256 game);
    error PostedMismatch(uint256 game);
    error ClaimCount(uint256 expected, uint256 given);
    error HaltMismatch(uint256 game);
    error InvalidInput(uint256 game);
    error AlreadyListed(uint256 game);
    /// @notice A side of `game` posted a list of `entries` entries, more than `maxListWeight`.
    error ListTooLong(uint256 game, uint256 entries);
    error AlreadyRequested(uint256 game);
    error NotRequested(uint256 game);
    error PublicationPending(uint256 game);
    error StillPlaying(uint256 id);
    error StillHeld(uint256 id);
    error InvalidHorizon(uint8 levels);
    error PromotionGasShort(uint256 left);
    /// @notice The named member's self-bond slash in challenge `id` failed with no reason, as one run out of gas does.
    error BondSlashFailed(uint256 id, address member);
    error NothingToClaim(address recipient);
    error NotProofs();
    error WrongExtension();
    /// @notice An extension's function was called on the extension's own address, not delegated from the game.
    error NotDelegated();

    /// @param vault_ The vault, already deployed, whose store names its holds.
    /// @param escrow_ The bond escrow over that vault.
    /// @param availability_ The vault's availability challenges, which publish a requested command. The game holds the
    /// same share of a slashed self-bond as they burn.
    /// @param genesisRoot_ The state root of an empty engine, before a log's first command.
    /// @param times The move time, the proof window and the session time, in seconds: each from a minute to a day,
    /// the proof window to 7 days.
    /// @param maxListWeight_ The most a side's list may weigh, at least one.
    constructor(
        Vault vault_,
        BondEscrow escrow_,
        Availability availability_,
        bytes32 genesisRoot_,
        uint64[3] memory times,
        uint64 maxListWeight_
    ) {
        if (
            times[0] < 1 minutes || times[0] > 1 days || times[1] < 1 minutes || times[1] > 7 days
                || times[2] < 1 minutes || times[2] > 1 days || maxListWeight_ == 0
        ) revert InvalidTerms();
        CheckpointStore store_ = vault_.checkpointStore();
        if (
            escrow_.vault() != address(vault_) || escrow_.usdc() != vault_.usdc()
                || address(availability_.vault()) != address(vault_) || address(store_.holds()) == address(0)
        ) revert WrongVault();
        vault = vault_;
        store = store_;
        holds = store_.holds();
        escrow = escrow_;
        availability = availability_;
        usdc = escrow_.usdc();
        genesisRoot = genesisRoot_;
        (moveTime, proofWindow, sessionTime) = (times[0], times[1], times[2]);
        maxListWeight = maxListWeight_;
        bondBurnBps = availability_.bondBurnBps();
    }

    /// @notice The game of challenge `id`'s defence in `slot`, 0 the reserved one.
    function gameOf(uint256 id, uint256 slot) public pure returns (uint256) {
        return id * SLOTS + slot;
    }

    /// @dev `game`, still playing in an open challenge.
    function _playing(uint256 game) internal view returns (Game storage g) {
        g = games[game];
        if (g.stage == Stage.None || g.stage == Stage.Over) revert WrongStage(game, g.stage);
    }

    /// @dev Challenge `id`, open and inside its defences' time.
    function _openChallenge(uint256 id) internal view returns (Challenge storage c) {
        c = challenges[id];
        if (c.status != Status.Open) revert NotOpen(id);
        if (block.timestamp >= uint256(c.openedAt) + moveTime) revert DefencesClosed(id);
    }

    /// @dev Opens challenge `id`'s defence in `slot` for `defender`, taking the replay bond in force from the caller.
    /// Reverts `BondAboveMax` when that bond is above `maxBond`.
    function _defend(uint256 id, Challenge storage c, uint256 slot, address defender, uint256 maxBond)
        internal
        returns (uint256 game)
    {
        game = gameOf(id, slot);
        // The reserved defence posts no bond: the named member's self-bond, which a strike slashes, stands behind it.
        uint256 amount = slot == RESERVED ? 0 : escrow.bondOf(BondEscrow.Kind.Replay);
        if (amount > maxBond) revert BondAboveMax(amount, maxBond);
        if (amount != 0) usdc.safeTransferFrom(msg.sender, address(this), amount);
        c.defences |= uint8(1 << slot);
        ++c.live;
        Game storage g = games[game];
        uint64 end = c.seq + 1;
        (g.defender, g.bond, g.lo, g.hi, g.due) = (defender, amount, c.start, end, c.openedAt + moveTime);
        g.stage = end - c.start == 1 ? Stage.Opening : Stage.Commands;
        (g.agreed, g.defenderClaim, g.challengerClaim, g.atTop) = (c.origin, Claim(c.root, c.prefix), c.claim, true);
        emit Defended(id, game, defender, amount);
    }

    /// @dev Reverts `NotAuthorized` unless `signature` and `pqSignature` are one whole pair's signatures over `digest`.
    /// The pair is signer epoch `epoch`'s. Once that epoch has ended, it may instead be the pair of the vault's current
    /// signer, while that signer is not retired. The ECDSA half gives the pair's address, and the vault's PQ verifier
    /// checks the ML-DSA-65 half under the pair's key. Both are read by the epoch, so a checkpoint posted again at the
    /// seq authorizes nothing. A current epoch that kept the ended one's address with another key authorizes under its
    /// own key.
    function _authorize(uint64 epoch, bytes32 digest, bytes calldata signature, bytes calldata pqSignature)
        internal
        view
    {
        address signer = ECDSA.recover(digest, signature);
        if (_signs(epoch, signer, digest, pqSignature)) return;
        // An epoch a promotion or a rotation ended: its key may be gone, so the current signer authorizes instead.
        uint64 current = vault.signerEpoch();
        if (current == epoch || signer != vault.checkpointSigner() || !_signs(current, signer, digest, pqSignature)) {
            revert NotAuthorized();
        }
    }

    /// @dev Returns whether `signature` and `pqSignature` sign `digest` with the admin key pair of a member. The member
    /// is the one that challenge `c`'s checkpoint identifies, whose self-bond a strike slashes. The registry records the
    /// pair.
    function _signedByNamed(Challenge storage c, bytes32 digest, bytes calldata signature, bytes calldata pqSignature)
        internal
        view
        returns (bool)
    {
        address member = _named(c);
        if (member == address(0)) return false;
        OperatorRegistry.Candidate memory candidate = vault.registry().candidateOf(member);
        return candidate.adminKey != address(0) && ECDSA.recover(digest, signature) == candidate.adminKey
            && PqCheck.accepts(vault.pqVerifier(), candidate.adminPqKeyId, digest, pqSignature);
    }

    /// @dev Whether `signer`, recovered from a digest's ECDSA half, and `pqSignature` are signer epoch `epoch`'s pair's
    /// signatures over `digest`.
    function _signs(uint64 epoch, address signer, bytes32 digest, bytes calldata pqSignature)
        private
        view
        returns (bool)
    {
        return signer == vault.signerAtEpoch(epoch)
            && PqCheck.accepts(vault.pqVerifier(), vault.signerPqAtEpoch(epoch), digest, pqSignature);
    }

    /// @dev Opens proving for `game` from `from`.
    function _openProving(Game storage g, uint64 from) internal {
        (g.stage, g.provingFrom) = (Stage.Proving, from);
    }

    /// @dev Reverts unless `game` is proving, opening it once its list move's time has passed.
    function _proving(uint256 game, Game storage g) internal {
        if (g.stage == Stage.Lists && !g.suspended && block.timestamp >= g.due) _openProving(g, g.due);
        if (g.stage != Stage.Proving) revert WrongStage(game, g.stage);
    }

    /// @dev Ends `game` with `outcome` and pays its defence's bond: to the challenger for a loss, back with the
    /// challenger's forfeited bond less the escrow's inconclusive share for a win (`_lost`), and less the escrow's
    /// inconclusive share, back to the defender, for an inconclusive game, the share and the whole bond of a defence
    /// whose claim and the challenger's were both false going to the house (`_toHouse`). A win ends the challenge as
    /// lost; the last game to end settles it. Once the vault no longer holds the checkpoint as challenged, it pays none
    /// of this and closes the challenge instead.
    function _end(uint256 game, Outcome outcome) internal {
        uint256 id = game / SLOTS;
        Challenge storage c = challenges[id];
        if (!_standing(c)) {
            _close(id);
            return;
        }
        Game storage g = games[game];
        (g.stage, g.outcome) = (Stage.Over, outcome);
        --c.live;
        (address defender, uint256 bond) = (g.defender, g.bond);
        emit GameEnded(game, outcome);
        if (outcome == Outcome.DefenderWon) {
            claimable[defender] += bond;
            _lost(id, c, defender);
            return;
        }
        if (outcome == Outcome.ChallengerWon) {
            claimable[c.challenger] += bond;
        } else {
            // Inconclusive, or both claims false: what the defence forfeits is house capital.
            uint256 forfeit = outcome == Outcome.Inconclusive
                ? Math.mulDiv(bond, escrow.inconclusiveForfeitBps(), BPS, Math.Rounding.Ceil)
                : bond;
            if (forfeit != bond) claimable[defender] += bond - forfeit;
            c.inconclusive = true;
            // The reserved defence posts no bond, so it forfeits nothing.
            if (forfeit != 0) _toHouse(false, 0, forfeit);
        }
        if (c.live == 0 && block.timestamp >= uint256(c.openedAt) + moveTime) _settle(id, c);
    }

    /// @dev Settles challenge `id`, every game ended: struck when the challenger won them all, else inconclusive.
    function _settle(uint256 id, Challenge storage c) internal {
        if (!_standing(c)) {
            _close(id);
            return;
        }
        if (!c.inconclusive) {
            _strike(id);
            return;
        }
        c.status = Status.Inconclusive;
        holds.release(c.seq);
        uint256 bond = c.bond;
        uint256 forfeited = escrow.settle(bond, BondEscrow.Outcome.Inconclusive);
        if (forfeited != 0) _toHouse(true, bond, forfeited);
        emit ChallengeEnded(id, Status.Inconclusive, address(0), 0);
    }

    /// @dev Pays `amount` of house capital, from escrow bond `bond` when `escrowed` and otherwise from what the game holds,
    /// to the vault, booked there as a surplus as `Vault.bookSurplus` does for anyone, a vault that takes no deposit now
    /// or holds less than a deposit's least leaving it for a later call; or, once the vault's exit has started and it
    /// books nothing more, to the vault's governance, which `Vault.releaseHouseRemainder` pays the house's remainder to.
    function _toHouse(bool escrowed, uint256 bond, uint256 amount) internal {
        bool open = vault.exitStartedAt() == 0;
        address house = open ? address(vault) : address(vault.governance());
        if (escrowed) {
            escrow.pay(bond, house, amount);
            escrow.claim(house);
        } else {
            usdc.safeTransfer(house, amount);
        }
        if (open) {
            try vault.bookSurplus() {} catch {}
        }
    }

    /// @dev Ends challenge `id` lost to the defence of `defender`: the escrow's inconclusive share of the challenger's
    /// forfeited bond, rounded up, is house capital and the rest is the defence's, so a challenger defending its own
    /// challenge pays at least that share; the games still playing close with their bonds and deposits returned.
    function _lost(uint256 id, Challenge storage c, address defender) internal {
        c.status = Status.Lost;
        _closeGames(id);
        holds.release(c.seq);
        uint256 bond = c.bond;
        uint256 forfeited = escrow.settle(bond, BondEscrow.Outcome.Lost);
        if (forfeited != 0) {
            uint256 share = Math.mulDiv(forfeited, escrow.inconclusiveForfeitBps(), BPS, Math.Rounding.Ceil);
            _toHouse(true, bond, share);
            if (share != forfeited) escrow.pay(bond, defender, forfeited - share);
        }
        emit ChallengeEnded(id, Status.Lost, address(0), 0);
    }

    /// @dev Ends challenge `id` won while its checkpoint still stands. Its signer epoch is struck while the hold still
    /// keeps the checkpoint unsettled. The hold then ends, and the challenger's bond returns. The named member's
    /// self-bond is slashed. `bondBurnBps` of it is held for the member's appeal, and the challenger is paid the rest.
    /// The games still playing close with their bonds and deposits returned. A slash that fails with no reason reverts
    /// `BondSlashFailed`, so no caller can spare the bond by sending too little gas for it.
    function _strike(uint256 id) internal {
        Challenge storage c = challenges[id];
        c.status = Status.Struck;
        _closeGames(id);
        (, bool paused) = store.strike(c.epoch);
        holds.release(c.seq);
        escrow.settle(c.bond, BondEscrow.Outcome.Won);
        address member = _named(c);
        uint256 slashed;
        if (member != address(0)) {
            Staking staking = vault.registry().staking();
            try staking.slashBond(member, type(uint256).max, address(this)) returns (uint256 taken) {
                slashed = taken;
                IERC20 monkey = staking.monkey();
                uint256 rest = _hold(member, c.epoch, taken, bondBurnBps);
                if (rest != 0) monkey.safeTransfer(c.challenger, rest);
            } catch (bytes memory reason) {
                // A refusal names its reason; a call that failed with none, as one run out of gas does, would let the
                // caller spare the member's self-bond.
                if (reason.length == 0) revert BondSlashFailed(id, member);
            }
        }
        emit ChallengeEnded(id, Status.Struck, member, slashed);
        if (paused) {
            if (gasleft() < PROMOTION_GAS) revert PromotionGasShort(gasleft());
            _promote();
        }
    }

    /// @dev Closes challenge `id`, its checkpoint struck by another dispute, with every bond and deposit returned.
    function _close(uint256 id) internal {
        Challenge storage c = challenges[id];
        c.status = Status.Closed;
        _closeGames(id);
        holds.release(c.seq);
        escrow.settle(c.bond, BondEscrow.Outcome.Won);
        emit ChallengeEnded(id, Status.Closed, address(0), 0);
    }

    /// @dev Closes challenge `id`'s games still playing, returning their bonds and deposits.
    function _closeGames(uint256 id) internal {
        for (uint256 slot; slot < SLOTS; ++slot) {
            uint256 game = gameOf(id, slot);
            Game storage g = games[game];
            if (g.stage == Stage.None || g.stage == Stage.Over) continue;
            (g.stage, g.outcome, g.suspended) = (Stage.Over, Outcome.Closed, false);
            claimable[g.defender] += g.bond;
            if (g.deposit != 0) (claimable[g.requester], g.deposit) = (claimable[g.requester] + g.deposit, 0);
            emit GameEnded(game, Outcome.Closed);
        }
        challenges[id].live = 0;
    }

    /// @dev Whether the vault still holds the checkpoint `c` challenged, as it was posted: one posted again under another
    /// signer epoch, or at another time or root, is another.
    function _standing(Challenge storage c) internal view returns (bool) {
        CheckpointStore.Stored memory record = store.checkpointAt(c.seq);
        return record.signer != address(0) && record.epoch == c.epoch && record.postedAt == c.postedAt
            && record.root == c.root;
    }

    /// @dev The member of the assignment `c`'s checkpoint names, once it held office under its epoch; zero otherwise,
    /// as `Availability` reads it.
    function _named(Challenge storage c) internal view returns (address) {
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

    /// @dev Asks the schedule the vault's registry names to promote; a refusal leaves it to a later call.
    function _promote() internal {
        OperatorRegistry registry = vault.registry();
        if (address(registry) == address(0)) return;
        OperatorSchedule schedule = registry.schedule();
        if (address(schedule) == address(0)) return;
        try schedule.promote() {} catch {}
    }

    /// @dev The hash a side's list is held to: of what it posted, or of no bytes when it posted none.
    function _listOf(bool posted, bytes32 hash) internal pure returns (bytes32) {
        return posted ? hash : keccak256("");
    }

    /// @dev How many parts an interval from `lo` to `hi` splits into: 16, or each point when it holds fewer.
    function _parts(uint64 lo, uint64 hi) internal pure returns (uint256) {
        uint256 width = hi - lo;
        return width < 16 ? width : 16;
    }

    /// @dev Point `i` of `parts` between `lo` and `hi`, evenly spaced, rounded down.
    function _point(uint64 lo, uint64 hi, uint256 parts, uint256 i) internal pure returns (uint64) {
        return lo + uint64((uint256(hi - lo) * i) / parts);
    }

    function _same(Claim memory a, Claim memory b) internal pure returns (bool) {
        return a.root == b.root && a.second == b.second;
    }

    /// @dev The command prefix after `prefix` extended by the command identity `entry`:
    /// SHA-256 of `engine.log.command-prefix.v1 ‖ prefix ‖ entry`, as Availability extends it.
    function _extend(bytes32 prefix, bytes32 entry) internal view returns (bytes32 hash) {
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

    /// @dev Returns whether the vault names `caller` as a dispute contract.
    function _isDisputeContract(address caller) internal view override returns (bool) {
        return vault.isDisputeContract(caller);
    }

    /// @dev Returns the MONKEY token the vault's registry's staking contract holds.
    function _holdToken() internal view override returns (IERC20) {
        return vault.registry().staking().monkey();
    }
}
