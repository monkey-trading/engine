// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";

import {BondBurn} from "../../src/BondBurn.sol";
import {BondHolds} from "../../src/BondHolds.sol";
import {Vault} from "../../src/Vault.sol";

/// @notice A test dispute contract that holds MONKEY for a member, so that the member can appeal the hold. Only its
/// deployer can make a hold. A real dispute contract holds only a share of a slashed self-bond, but this contract holds
/// all of the MONKEY that its deployer passes. Only tests use this contract.
contract TestHolds is BondHolds {
    using SafeERC20 for IERC20;

    address public immutable deployer;
    Vault public immutable vault;
    IERC20 public immutable monkey;

    constructor(Vault vault_, IERC20 monkey_) {
        deployer = msg.sender;
        vault = vault_;
        monkey = monkey_;
    }

    /// @notice Takes `amount` of MONKEY from the deployer and holds it for `member` under signer epoch `epoch`.
    function hold(address member, uint64 epoch, uint256 amount) external returns (uint256 holdId) {
        require(msg.sender == deployer, "deployer only");
        require(amount != 0, "zero amount");
        monkey.safeTransferFrom(msg.sender, address(this), amount);
        _hold(member, epoch, amount, uint16(BondBurn.BPS));
        holdId = holdCount;
    }

    function _isDisputeContract(address caller) internal view override returns (bool) {
        return vault.isDisputeContract(caller);
    }

    function _holdToken() internal view override returns (IERC20) {
        return monkey;
    }
}
