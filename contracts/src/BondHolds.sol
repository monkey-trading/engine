// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";
import {Math} from "@openzeppelin-contracts/utils/math/Math.sol";
import {SafeCast} from "@openzeppelin-contracts/utils/math/SafeCast.sol";

import {BondBurn, IBurnableToken} from "./BondBurn.sol";

/// @title BondHolds
/// @notice Holds the share of a slashed self-bond that is due to be burned, so that the member can appeal it first.
/// The fault proof, the input proof, the price vote and the replay dispute game hold the share in themselves. The
/// fault proof and the input proof share `StrikeReward`'s code for it. The rest of the bond pays as it would without
/// a hold, whatever an appeal decides. A challenger's part pays at once, and a prover's part is the epoch's reward.
/// @notice A dispute contract that the vault lists releases a hold, once (`releaseHold`). `BondAppeal` is the contract
/// that does so. It returns the held MONKEY to the member when MONKEY stakers uphold the member's appeal, and burns it
/// otherwise. The vault's dispute contracts are set when the vault deploys, and only the vault's timelock can add one
/// later.
abstract contract BondHoldStore {
    /// @notice A held share of MONKEY. It records the member it was slashed from, the time it was held, whether it
    /// has been released, the signer epoch the slash struck, and the amount. It takes two storage slots.
    struct Hold {
        address member;
        uint64 heldAt;
        bool released;
        uint64 epoch;
        uint192 amount;
    }

    /// @notice The number of holds this contract has made. Hold ids run from 1 to this count.
    uint256 public holdCount;
    mapping(uint256 holdId => Hold) internal heldShares;

    /// @notice `amount` of the self-bond slashed from `member`, under signer epoch `epoch`, is held as hold `holdId`.
    event BondHeld(uint256 indexed holdId, address indexed member, uint64 indexed epoch, uint256 amount);
    /// @notice Hold `holdId` was released. Its `amount` went to `to`, or was burned when `to` is the zero address.
    event HoldReleased(uint256 indexed holdId, address to, uint256 amount);

    /// @notice No hold has id `holdId`.
    error UnknownHold(uint256 holdId);
    /// @notice Hold `holdId` has been released already.
    error AlreadyReleased(uint256 holdId);
    /// @notice `caller` is not a dispute contract that the vault lists.
    error NotDisputeContract(address caller);

    /// @dev Returns whether the vault lists `caller` as a dispute contract. Only such a contract may release this
    /// contract's holds.
    function _isDisputeContract(address caller) internal view virtual returns (bool);

    /// @dev Returns the MONKEY token that the vault's registry's staking contract holds. The vault sets its registry
    /// once, and the registry's staking contract never changes. A hold's token is therefore the one this returns when
    /// the hold is released.
    function _holdToken() internal view virtual returns (IERC20);

    /// @dev Holds `bps` basis points of `slashed` and returns the rest. `slashed` is the MONKEY just slashed into this
    /// contract from `member`'s self-bond, under signer epoch `epoch`. The held amount is rounded up, as `BondBurn`
    /// rounds the burned share. Nothing is held when the share is zero. MONKEY's capped supply keeps the amount within
    /// 192 bits.
    function _hold(address member, uint64 epoch, uint256 slashed, uint16 bps) internal returns (uint256 rest) {
        uint256 held = Math.mulDiv(slashed, bps, BondBurn.BPS, Math.Rounding.Ceil);
        if (held != 0) {
            uint256 holdId = ++holdCount;
            heldShares[holdId] = Hold(member, uint64(block.timestamp), false, epoch, SafeCast.toUint192(held));
            emit BondHeld(holdId, member, epoch, held);
        }
        return slashed - held;
    }
}

/// @title BondHolds
/// @notice A held share's reads and its release, which `BondAppeal` calls. The replay dispute game keeps its holds in
/// `BondHoldStore` and serves these functions from its extension.
abstract contract BondHolds is BondHoldStore {
    using SafeERC20 for IERC20;

    /// @notice Returns hold `holdId`. A hold that does not exist has a zero member.
    function holdOf(uint256 holdId) external view returns (Hold memory) {
        return heldShares[holdId];
    }

    /// @notice Releases hold `holdId` to `to`, or burns it when `to` is the zero address. Only a dispute contract that
    /// the vault lists may call it, and only once for each hold.
    /// @dev Reverts `NotDisputeContract` for any other caller, `UnknownHold` for a hold that does not exist, and
    /// `AlreadyReleased` for a hold released before.
    function releaseHold(uint256 holdId, address to) external {
        if (!_isDisputeContract(msg.sender)) revert NotDisputeContract(msg.sender);
        Hold storage h = heldShares[holdId];
        if (h.member == address(0)) revert UnknownHold(holdId);
        if (h.released) revert AlreadyReleased(holdId);
        h.released = true;
        uint256 amount = h.amount;
        emit HoldReleased(holdId, to, amount);
        IERC20 token = _holdToken();
        if (to == address(0)) IBurnableToken(address(token)).burn(amount);
        else token.safeTransfer(to, amount);
    }
}
