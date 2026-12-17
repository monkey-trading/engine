// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";

import {BondEscrow} from "../../src/BondEscrow.sol";
import {Staking} from "../../src/Staking.sol";
import {TestDispute} from "./TestDispute.sol";

/// @notice A test dispute contract that also takes challenge bonds into `BondEscrow`: anyone challenges, the bond in
/// force taken from its own account, which approves this contract for it, and the deployer settles each bond and pays
/// its forfeit, as a dispute contract's own rules would, besides reserving and slashing stake as `TestDispute` does.
/// Tests and the dev scenarios only.
contract TestBondDispute is TestDispute {
    using SafeERC20 for IERC20;

    BondEscrow public immutable escrow;

    constructor(Staking staking_, BondEscrow escrow_) TestDispute(staking_) {
        escrow = escrow_;
    }

    /// @notice Opens a challenge of `kind`, its bond taken from the caller and posted in escrow.
    function challenge(BondEscrow.Kind kind) external returns (uint256 id, uint256 amount) {
        IERC20 usdc = escrow.usdc();
        uint256 bond = escrow.bondOf(kind);
        usdc.safeTransferFrom(msg.sender, address(this), bond);
        usdc.forceApprove(address(escrow), bond);
        return escrow.post(kind, msg.sender);
    }

    function settle(uint256 id, BondEscrow.Outcome outcome) external onlyDeployer returns (uint256) {
        return escrow.settle(id, outcome);
    }

    function pay(uint256 id, address recipient, uint256 amount) external onlyDeployer {
        escrow.pay(id, recipient, amount);
    }
}
