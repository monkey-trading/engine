// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {CheckpointStore} from "./CheckpointStore.sol";
import {Vault} from "./Vault.sol";

/// @title CheckpointHolds
/// @notice The vault's holds: which of its checkpoints its dispute contracts hold while their challenges are open. A
/// dispute contract holds a checkpoint only while the vault holds it inside its challenge window, and the hold keeps
/// its rights until that contract releases it, however long its challenge takes to resolve. Each hold is released on
/// its own: releasing one releases no other, whoever holds them.
/// @notice A hold covers the checkpoint and every later one. The vault's checkpoint store reads the earliest held
/// checkpoint here (`firstHeld`) and treats a checkpoint as settled only once its window has passed with no hold on it
/// or an earlier checkpoint: nothing proven against an unsettled checkpoint pays, the exit never takes one as its root,
/// and a strike refuses only unsettled checkpoints, so it never moves back past one a payment proved against.
/// @notice Holds are kept by seq. A dispute contract whose held checkpoint another dispute struck, so that the vault
/// no longer holds it, releases its hold (as `Availability.close` lets anyone ask), and until then the hold covers
/// whatever the vault posts at that seq and after, which errs on the side of paying nothing.
/// @dev Deployed after the vault at the address the vault's store names (`CheckpointStore.holds`), which the
/// constructor checks. There is no admin and no upgrade. The held seqs form a list sorted by seq, so the earliest is
/// read at once; a new hold walks back from the latest, past only held checkpoints later than its own, each of which
/// a challenge opened inside its window holds.
contract CheckpointHolds {
    /// @dev A held seq's entry: how many holds it has, and its neighbours in the list, each as seq + 1, zero for none.
    struct Entry {
        uint64 count;
        uint64 prev;
        uint64 next;
    }

    /// @notice The vault whose checkpoints are held.
    Vault public immutable vault;
    /// @notice The vault's checkpoint store, which reads the holds and names the dispute contracts.
    CheckpointStore public immutable store;

    /// @notice How many holds each dispute contract has on each seq.
    mapping(address holder => mapping(uint64 seq => uint256 holds)) public holdsOf;
    mapping(uint64 seq => Entry) private entries;
    /// @dev The earliest and latest held seq, each as seq + 1, zero while none is held.
    uint64 private head;
    uint64 private tail;

    /// @notice Dispute contract `holder` holds checkpoint `seq`, which now has `holds` holds in all.
    event CheckpointHeld(address indexed holder, uint64 indexed seq, uint256 holds);
    /// @notice Dispute contract `holder` released one of its holds on checkpoint `seq`, which now has `holds` in all.
    event CheckpointReleased(address indexed holder, uint64 indexed seq, uint256 holds);

    error WrongStore(address named);
    error NotDisputeContract(address caller);
    /// @notice The vault does not hold checkpoint `seq` inside its challenge window.
    error NotInWindow(uint64 seq);
    error NotHeld(address holder, uint64 seq);

    /// @param vault_ The vault, already deployed, whose store must name this contract as its holds.
    constructor(Vault vault_) {
        CheckpointStore store_ = vault_.checkpointStore();
        if (address(store_.holds()) != address(this)) revert WrongStore(address(store_.holds()));
        vault = vault_;
        store = store_;
    }

    /// @notice Holds checkpoint `seq` for the calling dispute contract, until it calls `release`.
    /// @dev Reverts `NotDisputeContract` unless the vault names the caller, and `NotInWindow` unless the vault holds
    /// the checkpoint and its challenge window has not passed.
    function hold(uint64 seq) external {
        if (!store.isDisputeContract(msg.sender)) revert NotDisputeContract(msg.sender);
        if (store.payableFrom(seq) <= block.timestamp) revert NotInWindow(seq);
        Entry storage entry = entries[seq];
        if (entry.count == 0) _insert(seq);
        uint256 holds = ++entry.count;
        ++holdsOf[msg.sender][seq];
        emit CheckpointHeld(msg.sender, seq, holds);
    }

    /// @notice Releases one of the calling dispute contract's holds on checkpoint `seq`.
    /// @dev Reverts `NotHeld` when the caller holds none.
    function release(uint64 seq) external {
        uint256 mine = holdsOf[msg.sender][seq];
        if (mine == 0) revert NotHeld(msg.sender, seq);
        holdsOf[msg.sender][seq] = mine - 1;
        Entry storage entry = entries[seq];
        uint256 holds = --entry.count;
        if (holds == 0) _remove(seq, entry);
        emit CheckpointReleased(msg.sender, seq, holds);
    }

    /// @notice The earliest held checkpoint's seq, if any is held: no checkpoint at or after it is settled.
    function firstHeld() external view returns (bool held, uint64 seq) {
        uint64 first = head;
        if (first != 0) (held, seq) = (true, first - 1);
    }

    /// @notice How many holds checkpoint `seq` has, from every dispute contract.
    function holdsAt(uint64 seq) external view returns (uint256) {
        return entries[seq].count;
    }

    /// @dev Links `seq` into the sorted list, walking back from the latest held seq.
    function _insert(uint64 seq) private {
        uint64 key = seq + 1;
        uint64 before = tail;
        while (before > key) before = entries[before - 1].prev;
        uint64 next = before == 0 ? head : entries[before - 1].next;
        Entry storage entry = entries[seq];
        (entry.prev, entry.next) = (before, next);
        if (before == 0) head = key;
        else entries[before - 1].next = key;
        if (next == 0) tail = key;
        else entries[next - 1].prev = key;
    }

    /// @dev Unlinks `seq`, whose last hold was released.
    function _remove(uint64 seq, Entry storage entry) private {
        (uint64 prev, uint64 next) = (entry.prev, entry.next);
        if (prev == 0) head = next;
        else entries[prev - 1].next = next;
        if (next == 0) tail = prev;
        else entries[next - 1].prev = prev;
        delete entries[seq];
    }
}
