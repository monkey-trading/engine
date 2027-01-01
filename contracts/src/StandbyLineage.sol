// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

/// @dev What the lineage reads of the vault's checkpoint store: the keys that signed a struck signer epoch.
interface IStruckKeys {
    function keyStruck(address key) external view returns (bool);
}

/// @title StandbyLineage
/// @notice The voucher of every standby key that the schedule's standby check registered, kept for good. A promotion
/// deletes the schedule's record of the key it installs, and a new registration replaces a candidate's record, but the
/// key's entry here stays. So the vouch chain of every key can still be read after the keys in it have been promoted or
/// replaced.
/// @notice A key's vouch chain is the list of standby keys that vouched for its registration: the key's voucher, if a
/// standby key vouched for it, then that key's voucher, and so on, up to the first key in the chain that the vault's
/// signer vouched for. A vouch by the vault's signer ends the chain and adds no key to it. The epoch rule of the
/// standby check covers that vouch. The number of keys in the chain is the key's depth, so a key that the vault's
/// signer vouched for has depth 0. A registration whose key would have a depth above `MAX_DEPTH` is refused
/// (`ChainTooDeep`), which bounds the walk at promotion.
/// @notice A key is struck (`struck`) when a key in its vouch chain was the signing key of a signer epoch that a strike
/// marked (`CheckpointStore.keyStruck`). The schedule promotes no struck key, whatever vouches the key holds. A key
/// stolen while it is a standby key may vouch for keys the thief holds. Once the stolen key is promoted and its epoch is
/// struck, no key below it in a chain is promoted.
/// @dev The standby check deploys it in its constructor and alone records through it. Not upgradeable, with no admin.
contract StandbyLineage {
    /// @notice The most standby keys a vouch chain may hold. A promotion reads a key's chain in full, for every member
    /// at the member limit before the one it promotes, and a strike keeps `PROMOTION_GAS` for that promotion. Four keys
    /// keep the promotion within it with every member's key at this depth.
    uint8 public constant MAX_DEPTH = 4;

    /// @dev A standby key's entry: the key whose vouch registered it, and the number of standby keys in its vouch
    /// chain. The voucher is the vault's signer at the time when the depth is 0, and a standby key otherwise. A key with
    /// no entry reads as depth 0 with no voucher.
    struct Link {
        address voucher;
        uint8 depth;
    }

    /// @notice The standby check that deployed this lineage, the one contract that records a key's voucher.
    address public immutable check;
    /// @notice The vault's checkpoint store, which records the keys that signed a struck signer epoch.
    IStruckKeys public immutable store;

    /// @dev Each registered standby key's entry, written once at its registration.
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

    /// @notice Records `voucher` as the voucher of standby key `key` and returns the key's depth. When `signer` is true,
    /// `voucher` is the vault's signer and the depth is 0. Otherwise `voucher` is a standby key, and the depth is one
    /// more than the voucher's.
    /// @notice Only the standby check calls it (`OnlyCheck`), once for each key it registers. It reverts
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

    /// @notice Returns whether a key in standby key `key`'s vouch chain was the signing key of a signer epoch that a
    /// strike marked (`CheckpointStore.keyStruck`). It reads at most `MAX_DEPTH` keys. A key that the vault's signer
    /// vouched for has no key in its chain, so it is never struck here.
    function struck(address key) external view returns (bool) {
        Link memory link = links[key];
        address voucher = link.voucher;
        for (uint256 left = link.depth; left != 0; --left) {
            if (store.keyStruck(voucher)) return true;
            // The last key in the chain was vouched for by the vault's signer, whose entry the walk does not need.
            if (left != 1) voucher = links[voucher].voucher;
        }
        return false;
    }

    /// @notice Returns standby key `key`'s voucher and depth. The voucher is the vault's signer at the time when the depth
    /// is 0, and a standby key otherwise. Both are zero for a key that the check never registered.
    function linkOf(address key) external view returns (address voucher, uint8 depth) {
        Link memory link = links[key];
        return (link.voucher, link.depth);
    }

    /// @notice Returns standby key `key`'s vouch chain: the standby keys that vouched for it, its own voucher first. The
    /// list is empty for a key that the vault's signer vouched for, and for a key that the check never registered.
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
