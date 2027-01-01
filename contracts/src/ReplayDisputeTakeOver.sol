// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "./Availability.sol";
import {BondEscrow} from "./BondEscrow.sol";
import {ReplayDisputeState} from "./ReplayDisputeState.sol";
import {Vault} from "./Vault.sol";

/// @title ReplayDisputeTakeOver
/// @notice `ReplayDispute`'s hand-over of a reserved defence (`takeOver`) and the digest that authorizes it
/// (`takeOverDigest`). `ReplayDispute` delegates every call it does not know to `ReplayDisputeExtension`, and the
/// extension delegates every call it does not know here. Each call therefore runs over the game's storage and at the
/// game's address, and `msg.sender` is the game's caller. See `ReplayDispute` for the rules.
/// @dev The extension is deployed after this contract, and rejects one deployed with other terms than its own. This
/// contract stores nothing of its own and runs only over the game's storage. `takeOver` and `takeOverDigest` revert
/// `NotDelegated` when called on this contract's own address. Its public getters read this contract's own storage,
/// which holds no challenge, game or hand-over.
contract ReplayDisputeTakeOver is ReplayDisputeState {
    /// @dev This contract's own address, which a delegated call never runs as.
    address private immutable self;
    /// @dev The EIP-712 domain's type.
    bytes32 private constant DOMAIN_TYPEHASH =
        keccak256("EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)");
    /// @dev The type a take-over's pair signs.
    bytes32 private constant TAKE_OVER_TYPEHASH =
        keccak256("TakeOver(address vault,uint256 game,address from,address to,uint64 lastHandOver)");

    constructor(
        Vault vault_,
        BondEscrow escrow_,
        Availability availability_,
        bytes32 genesisRoot_,
        uint64[3] memory times,
        uint64 maxListWeight_
    ) ReplayDisputeState(vault_, escrow_, availability_, genesisRoot_, times, maxListWeight_) {
        self = address(this);
    }

    /// @dev Refuses a call made to this contract as itself, not delegated from the game.
    modifier delegated() {
        if (address(this) == self) revert NotDelegated();
        _;
    }

    /// @notice Hands `game`, a reserved defence whose defender has stalled, to `to`. While its slot is still empty, it
    /// opens the defence for `to` instead.
    /// @notice A defender stalls once it leaves a move it owes unmade for half the move's time. An empty slot opens to
    /// a hand-over once half the first move's time has passed. A move changes hands at most once, also across a
    /// publication's pause. A new defender therefore keeps the rest of its move.
    /// @notice Two pairs may authorize a hand-over. One is the pair that authorizes the reserved defence's opening. The
    /// other is the admin key pair of the member the checkpoint identifies, as the registry records it. Either pair
    /// signs `takeOverDigest(game, defender, to)` with both halves. The defender is zero for an empty slot.
    /// @notice The digest also holds the move in which the defence last changed hands, so each authorization moves the
    /// defence once. The reserved defence posts no bond. A reserved defence that wins is paid to the account that
    /// defends it when the game ends.
    /// @dev Reverts `NotReserved` unless `game` is a reserved defence. Reverts `NotAuthorized` for no `to`, or unless
    /// one of the pairs signs. Reverts `NotStalled` before the defender stalls, or once the move has changed hands. For
    /// an empty slot it reverts as `defendReserved` does. Otherwise it reverts `WrongStage` unless the game plays.
    function takeOver(uint256 game, address to, bytes calldata signature, bytes calldata pqSignature)
        external
        delegated
    {
        if (game % SLOTS != RESERVED) revert NotReserved(game);
        // A defence held by no one would open again.
        if (to == address(0)) revert NotAuthorized();
        uint256 id = game / SLOTS;
        Challenge storage c = challenges[id];
        Game storage g = games[game];
        address from = g.defender;
        bytes32 digest = takeOverDigest(game, from, to);
        if (!_signedByNamed(c, digest, signature, pqSignature)) _authorize(c.epoch, digest, signature, pqSignature);
        if (from == address(0)) {
            _openChallenge(id);
            if (block.timestamp + moveTime / 2 < uint256(c.openedAt) + moveTime) revert NotStalled(game);
            _defend(id, c, RESERVED, to, 0);
        } else {
            _playing(game);
            if (!_stalled(g) || takenOverAt[game] == g.due) revert NotStalled(game);
            g.defender = to;
        }
        takenOverAt[game] = g.due;
        emit TakenOver(game, from, to);
    }

    /// @dev Whether `g`'s defender has left a move it owes unmade for half the move's time. It owes a round's claims,
    /// the opening or its list. The move must still be due, and no publication may hold the game.
    function _stalled(Game storage g) private view returns (bool) {
        bool owes = g.stage == Stage.Lists
            ? !g.defenderListed
            : (g.stage == Stage.Commands || g.stage == Stage.Opening || g.stage == Stage.Steps) && !g.challengerToMove;
        return owes && !g.suspended && block.timestamp < g.due && block.timestamp + moveTime / 2 >= g.due;
    }

    /// @notice The digest both halves of a pair sign to hand the reserved defence `game` from `from` to `to`, zero
    /// `from` for an empty slot. It is the EIP-712 digest of `TakeOver(vault, game, from, to, lastHandOver)` under this
    /// game's domain, `EngineReplayDispute` version 1 on this chain. `lastHandOver` is the game's `takenOverAt`. An
    /// admin key on a hardware wallet therefore signs it as typed data.
    function takeOverDigest(uint256 game, address from, address to) public view delegated returns (bytes32) {
        bytes32 domain = keccak256(
            abi.encode(DOMAIN_TYPEHASH, keccak256("EngineReplayDispute"), keccak256("1"), block.chainid, address(this))
        );
        bytes32 takeOver = keccak256(abi.encode(TAKE_OVER_TYPEHASH, address(vault), game, from, to, takenOverAt[game]));
        return keccak256(abi.encodePacked("\x19\x01", domain, takeOver));
    }
}
