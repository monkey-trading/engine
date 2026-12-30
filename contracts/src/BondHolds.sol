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
/// @notice The list can contain more than one `BondAppeal` contract, for example when the timelock adds a replacement.
/// An appeal's vote can end after the appeal period, and another appeal contract could then burn the hold as
/// unappealed. The appeal contract that opens a hold's appeal therefore records its own address on the hold
/// (`appealHold`). From then on, only that contract can release the hold. An appealed hold stays held for good if that
/// contract can never resolve the appeal.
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
    /// @dev The dispute contract that opened each hold's appeal. It is the zero address while no contract has.
    mapping(uint256 holdId => address appealContract) internal appealContractOf;

    /// @notice `amount` of the self-bond slashed from `member`, under signer epoch `epoch`, is held as hold `holdId`.
    event BondHeld(uint256 indexed holdId, address indexed member, uint64 indexed epoch, uint256 amount);
    /// @notice Hold `holdId` was released. Its `amount` went to `to`, or was burned when `to` is the zero address.
    event HoldReleased(uint256 indexed holdId, address to, uint256 amount);
    /// @notice Dispute contract `appealContract` opened hold `holdId`'s appeal. Only that contract can release the hold.
    event HoldAppealed(uint256 indexed holdId, address indexed appealContract);

    /// @notice No hold has id `holdId`.
    error UnknownHold(uint256 holdId);
    /// @notice Hold `holdId` has been released already.
    error AlreadyReleased(uint256 holdId);
    /// @notice `caller` is not a dispute contract that the vault lists.
    error NotDisputeContract(address caller);
    /// @notice Dispute contract `appealContract` opened hold `holdId`'s appeal. No other contract can appeal or release
    /// the hold.
    error AppealedElsewhere(uint256 holdId, address appealContract);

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

    /// @notice Returns the dispute contract that opened hold `holdId`'s appeal. Returns the zero address while no
    /// contract has.
    function appealedBy(uint256 holdId) external view returns (address) {
        return appealContractOf[holdId];
    }

    /// @notice Records the caller as the dispute contract that hears hold `holdId`'s appeal. From then on, only the
    /// caller can release the hold. These conditions apply to the call:
    /// - the vault lists the caller as a dispute contract;
    /// - the hold exists and has not been released;
    /// - no other contract has opened the hold's appeal.
    /// @dev Reverts `NotDisputeContract`, `UnknownHold`, `AlreadyReleased` or `AppealedElsewhere` when a condition
    /// fails, in that order.
    function appealHold(uint256 holdId) external {
        _heldFor(holdId);
        appealContractOf[holdId] = msg.sender;
        emit HoldAppealed(holdId, msg.sender);
    }

    /// @notice Releases hold `holdId` to `to`, or burns it when `to` is the zero address. These conditions apply to the
    /// call:
    /// - the vault lists the caller as a dispute contract;
    /// - the hold exists and has not been released;
    /// - no other contract has opened the hold's appeal.
    /// @dev Reverts `NotDisputeContract`, `UnknownHold`, `AlreadyReleased` or `AppealedElsewhere` when a condition
    /// fails, in that order.
    function releaseHold(uint256 holdId, address to) external {
        Hold storage h = _heldFor(holdId);
        h.released = true;
        uint256 amount = h.amount;
        emit HoldReleased(holdId, to, amount);
        IERC20 token = _holdToken();
        if (to == address(0)) IBurnableToken(address(token)).burn(amount);
        else token.safeTransfer(to, amount);
    }

    /// @dev Returns hold `holdId` for the caller to appeal or release. Reverts `NotDisputeContract` unless the vault
    /// lists the caller. Reverts `UnknownHold` for a hold that does not exist, and `AlreadyReleased` for a released
    /// one. Reverts `AppealedElsewhere` when another contract has opened the hold's appeal.
    function _heldFor(uint256 holdId) private view returns (Hold storage h) {
        if (!_isDisputeContract(msg.sender)) revert NotDisputeContract(msg.sender);
        h = heldShares[holdId];
        if (h.member == address(0)) revert UnknownHold(holdId);
        if (h.released) revert AlreadyReleased(holdId);
        address appealContract = appealContractOf[holdId];
        if (appealContract != address(0) && appealContract != msg.sender) {
            revert AppealedElsewhere(holdId, appealContract);
        }
    }
}
