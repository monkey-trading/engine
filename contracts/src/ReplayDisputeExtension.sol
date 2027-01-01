// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";
import {Math} from "@openzeppelin-contracts/utils/math/Math.sol";

import {Availability} from "./Availability.sol";
import {BondEscrow} from "./BondEscrow.sol";
import {BondHolds} from "./BondHolds.sol";
import {ReplayDisputeState} from "./ReplayDisputeState.sol";
import {ReplayDisputeTakeOver} from "./ReplayDisputeTakeOver.sol";
import {Vault} from "./Vault.sol";

/// @title ReplayDisputeExtension
/// @notice `ReplayDispute`'s rarer calls: a publication's request and its resumption, the timeouts and settlements that
/// end games and challenges, payments out, the horizon's raising and the reads. `ReplayDispute` delegates every call it
/// does not know here, so each runs over its storage and its address; see `ReplayDispute` for the rules. This contract
/// in turn delegates every call it does not know to `takeOverExtension`, the take-over extension, which hands a
/// reserved defence on.
/// @dev The take-over extension is deployed first, then this contract, then `ReplayDispute`. This contract rejects a
/// take-over extension deployed with other terms than its own, and the game rejects an extension deployed with other
/// terms than the game's. The functions marked `delegated` and the fallback revert `NotDelegated` when called on the
/// extension's own address. Its public getters read the extension's own storage, which holds no challenge, game or
/// hold. The hold functions that `BondHolds` defines find no hold there:
/// - `holdOf` returns an empty hold;
/// - `appealedBy` returns the zero address;
/// - `appealHold` and `releaseHold` revert.
contract ReplayDisputeExtension is ReplayDisputeState, BondHolds {
    using SafeERC20 for IERC20;

    /// @dev This contract's own address, which a delegated call never runs as.
    address private immutable self;
    /// @notice The contract this one delegates the calls it does not know to, deployed before it with the same terms.
    ReplayDisputeTakeOver public immutable takeOverExtension;

    /// @param takeOverExtension_ The take-over extension, deployed with the same vault, escrow, Availability, genesis
    /// root, times and list weight.
    /// @dev Reverts `WrongExtension` for a take-over extension deployed with other terms.
    constructor(
        Vault vault_,
        BondEscrow escrow_,
        Availability availability_,
        ReplayDisputeTakeOver takeOverExtension_,
        bytes32 genesisRoot_,
        uint64[3] memory times,
        uint64 maxListWeight_
    ) ReplayDisputeState(vault_, escrow_, availability_, genesisRoot_, times, maxListWeight_) {
        if (
            takeOverExtension_.vault() != vault_ || takeOverExtension_.escrow() != escrow_
                || takeOverExtension_.availability() != availability_
                || takeOverExtension_.genesisRoot() != genesisRoot_ || takeOverExtension_.moveTime() != times[0]
                || takeOverExtension_.proofWindow() != times[1] || takeOverExtension_.sessionTime() != times[2]
                || takeOverExtension_.maxListWeight() != maxListWeight_
        ) revert WrongExtension();
        self = address(this);
        takeOverExtension = takeOverExtension_;
    }

    /// @dev Refuses a call made to this contract as itself, not delegated by `ReplayDispute`.
    modifier delegated() {
        if (address(this) == self) revert NotDelegated();
        _;
    }

    /// @notice Runs every call that neither the game nor this contract knows in `takeOverExtension`, over the game's
    /// storage. The game's caller stays `msg.sender`.
    fallback() external delegated {
        address target = address(takeOverExtension);
        assembly ("memory-safe") {
            calldatacopy(0, 0, calldatasize())
            let ok := delegatecall(gas(), target, 0, calldatasize(), 0, 0)
            returndatacopy(0, 0, returndatasize())
            if iszero(ok) { revert(0, returndatasize()) }
            return(0, returndatasize())
        }
    }

    /// @notice A side of `game` asks, once, for the disputed command to be published, from the defender's I to the end
    /// of the lists. A command whose publication Availability already holds is read at once; otherwise the caller posts
    /// the availability bond in force as a deposit, approving this contract for it first, and every clock of the game
    /// waits for the publication.
    /// @param maxDeposit The most that the caller pays as the deposit, in USDC base units.
    /// @dev Reverts unless a side asks between the defender's I and proving, not past its move's due time and not
    /// asked already. Reverts `BondAboveMax` when the deposit it would take is above `maxDeposit`.
    function request(uint256 game, uint256 maxDeposit) external delegated {
        Game storage g = _playing(game);
        if (g.stage != Stage.Steps && g.stage != Stage.Lists) revert WrongStage(game, g.stage);
        if (msg.sender != g.defender && msg.sender != challenges[game / SLOTS].challenger) revert NotYourMove(game);
        if (g.requested) revert AlreadyRequested(game);
        if (block.timestamp >= g.due) revert MoveDue(game, g.due);
        g.requested = true;
        (uint256 id, Availability.Verdict verdict) = availability.requestCommand(
            challenges[game / SLOTS].seq,
            g.commandSeq,
            g.prefixBefore,
            g.defenderPrefix,
            Availability.Input(g.inputRoot, g.inputLength, g.inputSeal, g.sealLength)
        );
        if (verdict == Availability.Verdict.Contradicted) {
            _end(game, Outcome.ChallengerWon);
            return;
        }
        if (verdict == Availability.Verdict.Matched) return;
        uint256 deposit = escrow.bondOf(BondEscrow.Kind.Availability);
        if (deposit > maxDeposit) revert BondAboveMax(deposit, maxDeposit);
        usdc.safeTransferFrom(msg.sender, address(this), deposit);
        (g.request, g.requester, g.deposit, g.suspended) = (id, msg.sender, deposit, true);
        g.remaining = g.due - uint64(block.timestamp);
        emit PublicationRequested(game, msg.sender, id, deposit);
    }

    /// @notice Resumes `game` once its requested publication is answered or its deadline has passed. Anyone may call
    /// it. A publication that matches I pays its publisher's gas from the deposit and returns the rest, and the clocks
    /// resume from when it was answered with the time they had left. One that contradicts I, or none by the deadline,
    /// returns the deposit and loses the game for the defender, who posted the I; the request strikes nothing, as its
    /// prefixes are only the ones this defence posted. Once the vault no longer holds the checkpoint as challenged, the
    /// challenge closes instead, with every bond and the deposit returned. A move whose defence changed hands before
    /// the request keeps that hand-over as its one (`takenOverAt`).
    /// @dev Reverts `NotRequested` unless the game waits on a publication, and `PublicationPending` while it is open
    /// before its deadline.
    function resume(uint256 game) external delegated {
        Game storage g = games[game];
        if (!g.suspended) revert NotRequested(game);
        uint256 id = g.request;
        Availability.Challenge memory request_ = availability.challengeOf(id);
        if (request_.status == Availability.Status.Open) {
            if (block.timestamp < request_.dueAt) revert PublicationPending(game);
            // Closes the request, striking nothing.
            availability.strike(id);
            request_ = availability.challengeOf(id);
        }
        uint256 challengeId = game / SLOTS;
        if (!_standing(challenges[challengeId])) {
            _close(challengeId);
            return;
        }
        g.suspended = false;
        (address requester, uint256 deposit) = (g.requester, g.deposit);
        g.deposit = 0;
        Availability.Command memory command = availability.commandOf(id);
        if (request_.status != Availability.Status.Published || command.verdict == Availability.Verdict.Contradicted) {
            claimable[requester] += deposit;
            _end(game, Outcome.ChallengerWon);
            return;
        }
        // A request two games share pays its publisher once.
        uint256 gas;
        if (!publisherPaid[id]) {
            publisherPaid[id] = true;
            gas = Math.min(command.calldataBytes * availability.gasRate(), deposit);
            claimable[command.publisher] += gas;
        }
        claimable[requester] += deposit - gas;
        uint64 due = command.doneAt + g.remaining;
        // The move goes on, so a defence it handed on stays handed on.
        if (takenOverAt[game] == g.due) takenOverAt[game] = due;
        g.due = due;
        emit Resumed(game, due);
    }

    /// @notice Ends `game` past its due time: a missed move loses for the side whose move it was, and proving past its
    /// window and every session's time with no decision is inconclusive. Anyone may call it.
    /// @dev Reverts `MoveNotDue` before then, `Suspended` while a publication is awaited.
    function timeout(uint256 game) external delegated {
        Game storage g = _playing(game);
        if (g.suspended) revert Suspended(game);
        if (g.stage == Stage.Lists || g.stage == Stage.Proving) {
            if (g.stage == Stage.Lists) {
                if (block.timestamp < g.due) revert MoveNotDue(game, g.due);
                _openProving(g, g.due);
            }
            uint64 last = g.provingFrom + proofWindow + sessionTime;
            if (block.timestamp < last) revert MoveNotDue(game, last);
            _end(game, Outcome.Inconclusive);
            return;
        }
        if (block.timestamp < g.due) revert MoveNotDue(game, g.due);
        bool challengerMissed = g.challengerToMove && g.stage != Stage.Opening;
        _end(game, challengerMissed ? Outcome.DefenderWon : Outcome.ChallengerWon);
    }

    /// @notice Settles challenge `id` once its defences' time has passed with none open, so the challenger won every
    /// game there was: the checkpoint is struck. Anyone may call it.
    /// @dev Reverts `NotOpen` unless the challenge is open, `MoveNotDue` before the defences' time ends, and
    /// `StillPlaying` while a game is.
    function settle(uint256 id) external delegated {
        Challenge storage c = challenges[id];
        if (c.status != Status.Open) revert NotOpen(id);
        uint64 closesAt = c.openedAt + moveTime;
        if (block.timestamp < closesAt) revert MoveNotDue(id, closesAt);
        if (c.live != 0) revert StillPlaying(id);
        _settle(id, c);
    }

    /// @notice Closes challenge `id`, whose checkpoint the vault no longer holds as it was challenged, another dispute
    /// having struck it: its hold ends, and its bond, the defences' bonds and any deposit return. Anyone may call it.
    /// @dev Reverts `NotOpen` unless the challenge is open, and `StillHeld` while the vault holds the checkpoint.
    function close(uint256 id) external delegated {
        Challenge storage c = challenges[id];
        if (c.status != Status.Open) revert NotOpen(id);
        if (_standing(c)) revert StillHeld(id);
        _close(id);
    }

    /// @notice Pays `recipient` everything the game holds for it. Anyone may call it; the USDC always goes to
    /// `recipient`.
    function claim(address recipient) external delegated returns (uint256 amount) {
        amount = claimable[recipient];
        if (amount == 0) revert NothingToClaim(recipient);
        claimable[recipient] = 0;
        emit Claimed(recipient, amount);
        usdc.safeTransfer(recipient, amount);
    }

    /// @notice Raises the rounds of 16 a command's micro-steps take, for a release whose engine's horizon is past the
    /// current one; a game already inside a command keeps its own. Only the vault's timelock calls it.
    function raiseHorizon(uint8 levels) external delegated {
        if (msg.sender != address(vault.governance())) revert NotGovernance();
        if (levels <= horizonLevels || levels > MAX_HORIZON_LEVELS) revert InvalidHorizon(levels);
        horizonLevels = levels;
        emit HorizonRaised(levels);
    }

    function challengeOf(uint256 id) external view delegated returns (Challenge memory) {
        return challenges[id];
    }

    function gameAt(uint256 game) external view delegated returns (Game memory) {
        return games[game];
    }

    /// @notice The points `game`'s next claims are at, all but the interval's two ends.
    function points(uint256 game) external view delegated returns (uint64[] memory interior) {
        Game storage g = games[game];
        uint256 parts = _parts(g.lo, g.hi);
        interior = new uint64[](parts - 1);
        for (uint256 i = 1; i < parts; ++i) {
            interior[i - 1] = _point(g.lo, g.hi, parts, i);
        }
    }
}
