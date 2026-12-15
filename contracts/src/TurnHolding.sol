// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {LogHeads} from "./LogHeads.sol";
import {OperatorSchedule} from "./OperatorSchedule.sol";

/// @dev The registry's record of whom each release belongs to.
interface IReleaseOwners {
    function releaseOwner(bytes32 release) external view returns (address);
}

/// @title TurnHolding
/// @notice The walk behind `OperatorRegistry.holdsTurn`, apart from the registry so the registry stays within
/// EIP-170. The registry deploys it and asks it alone; it keeps no state and reads the registry's release owners
/// back from its caller.
/// @dev Not upgradeable.
contract TurnHolding {
    /// @dev `OperatorSchedule.Turn.reason` for a promotion.
    uint8 private constant PROMOTED = 2;

    /// @dev How many drawn turns back from the turn in effect `holdsTurn` walks: as far as a member
    /// taking a turn looks for the keys (the node's `SOURCE_LOOKBACK`), a week of turns no member took,
    /// past which the governance fallback applies.
    uint256 private constant HOLDER_LOOKBACK = 7;

    /// @notice Whether `candidate` holds a turn of `turns`, or may hold the keys the turn in effect's member
    /// takes, for the calling registry, which named an operator of its own last at `namedSince`. Before any turn
    /// starts, and once the registry has named an operator of its own after the turn in effect ended, a member
    /// of the last drawn turn holds one. Otherwise, a member that held any assignment of the turn in effect or of
    /// the last drawn turn; the candidate the release whose enclave holds the keys belongs to
    /// (`LogHeads.freshRelease`, the caller's `releaseOwner`), none while the newest verified head was signed before
    /// `registryTurn` began; and, walking back from the turn in effect, the members of the turn drawn
    /// before each turn that
    /// may hold the keys: once a head latched that earlier turn's latest assignment, or it is a promotion,
    /// only its member, and the walk ends; otherwise any member that held an assignment of it, which a take
    /// before a skip leaves the keys with, the later turn's source among them, and the walk goes on to it,
    /// since no member took the keys from its source. The walk stops, and the source of the last turn it
    /// reached may hold the keys, at the first drawn turn, where the registry named an operator of its own
    /// after the earlier turn ended, by an installation or an election while rotation was off, and
    /// `HOLDER_LOOKBACK` turns back.
    function holdsTurn(OperatorSchedule turns, uint64 namedSince, address candidate) external view returns (bool) {
        (uint64 turn, OperatorSchedule.Turn memory named) = turns.turnAt(uint64(block.timestamp));
        if (_held(turns, turns.lastDrawnTurn(), candidate)) return true;
        if (turn == 0 || _namedAfter(turns, turn, namedSince)) return false;
        if (_held(turns, turn, candidate)) return true;
        LogHeads heads = turns.logHeads();
        bytes32 release = heads.freshRelease();
        if (release != 0 && IReleaseOwners(msg.sender).releaseOwner(release) == candidate) return true;
        for (uint256 back = 0;; ++back) {
            turn = named.prior;
            // Short of a stop, the registry named the earlier turn's member at the draw, so the source
            // held an assignment of it.
            if (back == HOLDER_LOOKBACK || turn == 0 || _namedAfter(turns, turn, namedSince)) {
                return candidate == named.source;
            }
            named = turns.turnOf(turn);
            (uint64 latchedAt,,,,) = heads.latches(turn, named.position);
            if (latchedAt != 0 || named.reason == PROMOTED) return candidate == named.candidate;
            if (_held(turns, turn, candidate)) return true;
        }
    }

    /// @dev Whether the registry, which named an operator of its own last at `namedSince`, did so after `turn`
    /// of `turns` ended, by an installation or an election while rotation was off.
    function _namedAfter(OperatorSchedule turns, uint64 turn, uint64 namedSince) private view returns (bool) {
        return namedSince >= turns.boundary(turn + 1);
    }

    /// @dev Whether `candidate` held any assignment of `turn` in `turns`.
    function _held(OperatorSchedule turns, uint64 turn, address candidate) private view returns (bool) {
        return turns.heldTurn(turn, candidate);
    }
}
