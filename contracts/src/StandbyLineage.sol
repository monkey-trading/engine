// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

/// @dev What the lineage reads of the vault's checkpoint store. The store records the keys that signed a struck signer
/// epoch.
interface IStruckKeys {
    function keyStruck(address key) external view returns (bool);
}

/// @title StandbyLineage
/// @notice Stores permanently the voucher of every standby key that the schedule's standby check registered. A
/// promotion deletes the schedule's record of the key that it installs. A new registration replaces a candidate's
/// record. The key's entry here stays in both cases, so every key's vouch chain can still be read later.
/// @notice A key's vouch chain lists the standby keys that vouched for its registration, one after another. The chain
/// starts with the key's own voucher, when that voucher is a standby key. It goes on with that key's voucher, and so
/// on. It ends at the first key whose voucher was the vault's signer. A vouch by the vault's signer adds no key to the
/// chain. The standby check's epoch rule covers that vouch.
/// @notice The number of keys in a key's chain is the key's depth. A key that the vault's signer vouched for has
/// depth 0. A registration is rejected when its key's depth would be above `MAX_DEPTH` (`ChainTooDeep`). The cap bounds
/// the reads of a chain at promotion.
/// @notice A key is struck (`struck`) when its vouch chain holds the signing key of a signer epoch that a strike marked
/// (`CheckpointStore.keyStruck`). The schedule promotes no such key, whatever vouches the key holds. Suppose that a
/// thief steals a standby key, and the stolen key vouches for the registration of keys that the thief holds. Once the
/// stolen key is promoted and a strike marks its epoch, no key below it in a chain is promoted.
/// @dev The standby check deploys the lineage in its constructor, and the check alone records in the lineage. The
/// lineage is not upgradeable and has no admin.
contract StandbyLineage {
    /// @notice The most standby keys that a vouch chain may hold, four. A promotion reads each member's chain in full. A
    /// strike keeps its dispute contract's `PROMOTION_GAS` for the promotion that it asks for. `StrikeReward`,
    /// `Availability`, `PriceVote` and `ReplayDisputeState` each declare one. At the member limit, with every member's
    /// key at this depth, the promotion stays within that reserve.
    uint8 public constant MAX_DEPTH = 4;

    /// @dev A standby key's entry. `voucher` is the key whose vouch registered it, and `depth` is the number of
    /// standby keys in its vouch chain. At depth 0, the voucher was the vault's signer. At any other depth, it is a
    /// standby key. A key with no entry reads as depth 0 with no voucher.
    struct Link {
        address voucher;
        uint8 depth;
    }

    /// @notice The standby check that deployed this lineage. It is the only contract that records a key's voucher.
    address public immutable check;
    /// @notice The vault's checkpoint store, which records the keys that signed a struck signer epoch.
    IStruckKeys public immutable store;

    /// @dev Each registered standby key's entry. The standby check writes it once, at the key's registration.
    mapping(address key => Link) private links;

    /// @notice Only the standby check that deployed this lineage records a key's voucher.
    error OnlyCheck();
    /// @notice The vouching standby key `voucher` already has `MAX_DEPTH` keys in its vouch chain, so a key it vouches
    /// for would have more.
    error ChainTooDeep(address voucher);

    /// @param store_ The vault's checkpoint store.
    constructor(IStruckKeys store_) {
        check = msg.sender;
        store = store_;
    }

    /// @notice Records `voucher` as the voucher of standby key `key`, and returns the key's depth. When `signer` is
    /// true, `voucher` is the vault's signer and the depth is 0. Otherwise `voucher` is a standby key, and the depth is
    /// one more than the voucher's.
    /// @notice Only the standby check calls it (`OnlyCheck`), once for each key that it registers. It reverts
    /// `ChainTooDeep` when the depth would be above `MAX_DEPTH`.
    function record(address key, address voucher, bool signer) external returns (uint8 depth) {
        if (msg.sender != check) revert OnlyCheck();
        if (!signer) {
            depth = links[voucher].depth;
            if (depth == MAX_DEPTH) revert ChainTooDeep(voucher);
            ++depth;
        }
        links[key] = Link(voucher, depth);
    }

    /// @notice Returns whether standby key `key`'s vouch chain holds the signing key of a signer epoch that a strike
    /// marked (`CheckpointStore.keyStruck`). It checks at most `MAX_DEPTH` keys. A key that the vault's signer vouched
    /// for has an empty chain, so this returns false for it. It does not check `key` itself.
    function struck(address key) external view returns (bool) {
        Link memory link = links[key];
        address voucher = link.voucher;
        for (uint256 left = link.depth; left != 0; --left) {
            if (store.keyStruck(voucher)) return true;
            // The vault's signer vouched for the last key in the chain, so this loop needs no entry past that key.
            if (left != 1) voucher = links[voucher].voucher;
        }
        return false;
    }

    /// @notice Returns standby key `key`'s voucher and depth. At depth 0, the voucher was the vault's signer. At
    /// any other depth, it is a standby key. Both are zero for a key that the check never registered.
    function linkOf(address key) external view returns (address voucher, uint8 depth) {
        Link memory link = links[key];
        return (link.voucher, link.depth);
    }

    /// @notice Returns standby key `key`'s vouch chain, the standby keys that vouched for it, its own voucher first.
    /// The list is empty for a key that the vault's signer vouched for. It is also empty for a key that the check never
    /// registered.
    function chainOf(address key) external view returns (address[] memory chain) {
        Link memory link = links[key];
        chain = new address[](link.depth);
        address voucher = link.voucher;
        for (uint256 i = 0; i < chain.length; ++i) {
            chain[i] = voucher;
            voucher = links[voucher].voucher;
        }
    }
}
