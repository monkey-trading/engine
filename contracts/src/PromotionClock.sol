// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {OperatorSchedule} from "./OperatorSchedule.sol";
import {Vault} from "./Vault.sol";

/// @title PromotionClock
/// @notice When `OperatorSchedule.promote` and `skip` come due, as `promotionDueAt` and `skipDueAt` state, apart
/// from the schedule so the schedule stays within EIP-170. The schedule deploys it and asks it alone; it keeps no
/// state and reads the schedule back from its caller.
/// @dev Not upgradeable.
contract PromotionClock {
    /// @dev `OperatorSchedule.Turn.reason` for a skip and for a promotion.
    uint8 private constant SKIPPED = 1;
    uint8 private constant PROMOTED = 2;

    /// @notice The time from which the calling schedule's promotion count passes for signer epoch `epoch`, as
    /// `promotionDueAt` states, while a turn names the operator: each path scans at most `heartbeatMisses + 1` slots.
    function dueAt(uint64 epoch) external view returns (uint64 due) {
        OperatorSchedule schedule = OperatorSchedule(msg.sender);
        (uint64 interval,, uint64 misses,) = schedule.liveness();
        uint64 changed = _vault(schedule).signerSince() / interval;
        uint64 since = changed;
        (,,,, uint64 postedAt) = schedule.logHeads().heads(epoch);
        if (postedAt / interval > since) since = postedAt / interval;
        due = _counted(schedule, since, misses, interval);
        (uint64 turn, OperatorSchedule.Turn memory named) = schedule.turnAt(uint64(block.timestamp));
        // A set's members are registered candidates, never zero, so a set of fewer than two has none at index 1.
        if (schedule.memberOf(named.setId, 1).candidate == address(0) || _latched(schedule, turn, named.position)) {
            return due;
        }
        since = schedule.boundary(turn) / interval;
        if (changed > since) since = changed;
        uint64 untaken = _counted(schedule, since, misses + 1, interval);
        if (named.reason == SKIPPED) {
            (, uint64 window) = _skipDue(schedule);
            if (window > untaken) untaken = window;
        }
        if (untaken < due) due = untaken;
    }

    /// @notice The calling schedule's turn in effect and the time from which a skip of its current assignment
    /// passes, as `skipDueAt` states, while a turn names the operator.
    function skipDue() external view returns (uint64 turn, uint64 due) {
        return _skipDue(OperatorSchedule(msg.sender));
    }

    function _skipDue(OperatorSchedule schedule) private view returns (uint64 turn, uint64) {
        OperatorSchedule.Turn memory named;
        (turn, named) = schedule.turnAt(uint64(block.timestamp));
        Vault vault = _vault(schedule);
        if (
            named.reason == PROMOTED || _latched(schedule, turn, named.position)
                || vault.checkpointSigner() == address(0)
        ) {
            return (turn, type(uint64).max);
        }
        (uint64 interval,,,) = schedule.liveness();
        uint64 since = schedule.boundary(turn) / interval;
        (OperatorSchedule.Assignment memory assignment,,) = schedule.assignmentHeadOf(turn, named.position);
        uint64 at = assignment.at / interval;
        if (at > since) since = at;
        at = vault.signerSince() / interval;
        if (at > since) since = at;
        (uint16 slots,,) = schedule.takeWindow();
        return (turn, _counted(schedule, since, slots, interval));
    }

    /// @dev The earliest block time at which `count` complete slots after slot `since` are all marked,
    /// assuming every later slot is: the latest unmarked one among the `count` complete slots before the
    /// current one, if after `since`, restarts the count. A mark counts for its slot only while it was made
    /// under `interval`.
    function _counted(OperatorSchedule schedule, uint64 since, uint64 count, uint64 interval)
        private
        view
        returns (uint64)
    {
        uint64 current = uint64(block.timestamp) / interval;
        for (uint64 slot = current - 1; slot > since && slot + count >= current; --slot) {
            (uint64 markedAt,) = schedule.marks(slot);
            if (markedAt == 0 || markedAt / interval != slot) {
                since = slot;
                break;
            }
        }
        return (since + count + 1) * interval;
    }

    /// @dev Whether a head latched turn `turn`'s assignment at `position`.
    function _latched(OperatorSchedule schedule, uint64 turn, uint16 position) private view returns (bool) {
        (uint64 at,,,,) = schedule.logHeads().latches(turn, position);
        return at != 0;
    }

    function _vault(OperatorSchedule schedule) private view returns (Vault) {
        return Vault(address(schedule.registry().vault()));
    }
}
