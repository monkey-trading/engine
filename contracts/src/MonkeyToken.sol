// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ERC20} from "@openzeppelin-contracts/token/ERC20/ERC20.sol";
import {ERC20Capped} from "@openzeppelin-contracts/token/ERC20/extensions/ERC20Capped.sol";

/// @title MonkeyToken
/// @notice MONKEY, the token traders earn from fixed ten-minute emission budgets shared by their
/// realised losses. The `MonkeyMinter` that deploys it is its only minter, and mints only what a posted
/// engine checkpoint entitles an account to. The cap is the emission schedule's nominal maximum supply.
/// @dev MONKEY has 18 decimals. The engine counts entitlements in base units of 10^-18 MONKEY. The
/// token has no owner, and the minter is the only account that can mint. Cancelled emission budgets are
/// never minted.
/// @dev A holder may burn its own MONKEY with `burn`, which lowers the total supply. The dispute contracts
/// burn their share of each slashed self-bond this way. A burn frees room under the cap, but the minter
/// never mints that MONKEY again. The minter limits what it mints by the total it has minted against
/// what the emission schedule has released, not by the supply.
contract MonkeyToken is ERC20Capped {
    /// @notice The only address that may mint: the `MonkeyMinter` that deployed this token.
    address public immutable minter;

    error NotMinter(address caller);

    /// @param cap_ The nominal maximum supply in base units.
    constructor(uint256 cap_) ERC20("MONKEY", "MONKEY") ERC20Capped(cap_) {
        minter = msg.sender;
    }

    /// @notice Mints `amount` base units to `to`. Only the minter may call it, and never past the cap.
    function mint(address to, uint256 amount) external {
        if (msg.sender != minter) revert NotMinter(msg.sender);
        _mint(to, amount);
    }

    /// @notice Burns `amount` base units of the caller's MONKEY, which lowers the total supply. It reverts
    /// with `ERC20InsufficientBalance` when the caller holds less than `amount`.
    function burn(uint256 amount) external {
        _burn(msg.sender, amount);
    }
}
