// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";

/// @title SubAccount
/// @notice A trader's sub-account: an address the vault pays like any other, whose tokens can only
/// go to its owner. `SubAccountFactory` deploys it as a minimal clone of this contract at the
/// address the engine derives from the owner and the sub-account's index.
/// @dev No immutables, so the runtime code is the same wherever this deploys. Not upgradeable: no
/// function changes the owner, moves tokens anywhere else, or takes ether.
contract SubAccount {
    using SafeERC20 for IERC20;

    /// @notice The only address this sub-account pays; zero only on a clone not yet initialised.
    address public owner;

    /// @notice `amount` of `token`, this sub-account's whole balance of it, paid to `owner`.
    event Swept(address indexed token, address indexed owner, uint256 amount);

    error AlreadyInitialized();
    error ZeroOwner();

    /// @dev Locks the implementation itself, so no one can initialise it.
    constructor() {
        owner = address(this);
    }

    /// @notice Sets the owner of a clone, once.
    /// @dev Anyone may call it while the owner is unset. That is safe only because
    /// `SubAccountFactory.deploy` clones and initialises in one call, so no clone at a factory
    /// address is ever seen with no owner.
    function initialize(address owner_) external {
        if (owner != address(0)) revert AlreadyInitialized();
        if (owner_ == address(0)) revert ZeroOwner();
        owner = owner_;
    }

    /// @notice Pays this sub-account's whole balance of `token` to its owner. Anyone may call it;
    /// the tokens always go to `owner`. A zero balance transfers nothing and emits nothing.
    /// @return amount The base units paid.
    function sweep(IERC20 token) external returns (uint256 amount) {
        amount = token.balanceOf(address(this));
        if (amount == 0) return 0;
        address to = owner;
        emit Swept(address(token), to, amount);
        token.safeTransfer(to, amount);
    }
}
