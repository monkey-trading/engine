// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {Math} from "@openzeppelin-contracts/utils/math/Math.sol";

/// @notice A token whose holders can each burn their own balance. `MonkeyToken` is such a token.
interface IBurnableToken {
    /// @notice Burns `amount` of the caller's tokens, which lowers the total supply.
    function burn(uint256 amount) external;
}

/// @title BondBurn
/// @notice Sets a fixed share of every slashed self-bond aside to be burned, whoever proves the fault. `Availability`
/// burns the share at once. Every other dispute contract holds it for the member's appeal first (`BondHolds`), and
/// burns it unless the member appeals and MONKEY stakers uphold the appeal (`BondAppeal`). The prover or challenger
/// is paid the rest of the bond.
/// @notice A member holds the key it signs with, so it can commit to a proof against itself, or challenge its own
/// checkpoint, before it cheats. Without a burn, the member would win its whole slashed bond back. With one, every
/// proven fault costs the member the burned share, unless stakers uphold its appeal.
/// @notice A burn calls the MONKEY token's `burn` function, which lowers MONKEY's total supply by the same amount.
/// @dev Each dispute contract that slashes a self-bond receives the share in its constructor and stores it for its
/// life. The replay dispute game reads the share of the availability contract it is deployed over.
library BondBurn {
    /// @notice The basis points in a whole.
    uint256 internal constant BPS = 10_000;

    /// @notice A share of `bps` basis points is outside 1 to 9,999. A share of zero would let a member win its whole
    /// bond back, and a share of the whole bond would pay an honest prover nothing.
    error InvalidBondBurn(uint256 bps);

    /// @notice `amount` of the self-bond slashed from `member` was burned.
    event BondBurned(address indexed member, uint256 amount);

    /// @notice Returns `bps` once it is from 1 to 9,999, and reverts `InvalidBondBurn` otherwise.
    function check(uint16 bps) internal pure returns (uint16) {
        if (bps == 0 || bps >= BPS) revert InvalidBondBurn(bps);
        return bps;
    }

    /// @notice Burns `bps` basis points of `slashed`, the self-bond just slashed from `member` into this contract in
    /// `token`, and returns the rest. The burned amount is rounded up, so the member never keeps more than the share
    /// allows.
    /// @dev `token` is MONKEY, the staking contract's token, which this contract burns through `IBurnableToken`.
    function burn(IERC20 token, address member, uint256 slashed, uint16 bps) internal returns (uint256 rest) {
        uint256 burned = Math.mulDiv(slashed, bps, BPS, Math.Rounding.Ceil);
        if (burned != 0) {
            IBurnableToken(address(token)).burn(burned);
            emit BondBurned(member, burned);
        }
        return slashed - burned;
    }
}
