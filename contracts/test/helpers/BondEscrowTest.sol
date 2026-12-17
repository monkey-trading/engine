// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {Test} from "forge-std/Test.sol";

import {BondEscrow} from "../../src/BondEscrow.sol";
import {PqVerifier} from "../../src/PqVerifier.sol";
import {Staking} from "../../src/Staking.sol";
import {DisputeVaultStandIn} from "../mocks/DisputeVaultStandIn.sol";
import {MockUSDC} from "../mocks/MockUSDC.sol";
import {TestBondDispute} from "../mocks/TestBondDispute.sol";

/// @notice An escrow at #1675's interim values over a stand-in vault that names two test dispute contracts, which
/// take no stake.
abstract contract BondEscrowTest is Test {
    /// The interim values: #1675's bonds, in USDC base units, and inconclusive forfeit, and the owner's cap of 8 times
    /// the base bond and 30 days to each halving.
    uint256 internal constant AVAILABILITY_BOND = 5_000e6;
    uint256 internal constant PRICE_BOND = 25_000e6;
    uint256 internal constant REPLAY_BOND = 25_000e6;
    uint256 internal constant FORFEIT_BPS = 2_000;
    uint256 internal constant MAX_MULTIPLE = 8;
    uint256 internal constant HALVING = 30 days;

    MockUSDC internal usdc;
    DisputeVaultStandIn internal standIn;
    BondEscrow internal escrow;
    TestBondDispute internal availability;
    TestBondDispute internal prices;

    function _deployEscrow() internal {
        usdc = new MockUSDC();
        standIn = new DisputeVaultStandIn(makeAddr("stand-in signer"), PqVerifier(address(0)));
        escrow = new BondEscrow(
            usdc, address(standIn), AVAILABILITY_BOND, PRICE_BOND, REPLAY_BOND, FORFEIT_BPS, MAX_MULTIPLE, HALVING
        );
        availability = _named();
        prices = _named();
    }

    /// @dev An escrow over the stand-in with every kind's base bond `base`, forfeit `bps`, the interim cap and halving,
    /// and a test dispute contract the stand-in names.
    function _escrowOf(IERC20 token, uint256 base, uint256 bps)
        internal
        returns (BondEscrow other, TestBondDispute dispute)
    {
        other = new BondEscrow(token, address(standIn), base, base, base, bps, MAX_MULTIPLE, HALVING);
        dispute = new TestBondDispute(Staking(address(0)), other);
        standIn.name(address(dispute), true);
    }

    /// @dev A test dispute contract the stand-in names.
    function _named() internal returns (TestBondDispute dispute) {
        dispute = new TestBondDispute(Staking(address(0)), escrow);
        standIn.name(address(dispute), true);
    }

    /// @dev Has `challenger`, funded and approving `dispute` for the bond in force, open a challenge of `kind` through
    /// it.
    function _challenge(TestBondDispute dispute, address challenger, BondEscrow.Kind kind)
        internal
        returns (uint256 id, uint256 amount)
    {
        amount = escrow.bondOf(kind);
        usdc.mint(challenger, amount);
        vm.startPrank(challenger);
        usdc.approve(address(dispute), amount);
        (id, amount) = dispute.challenge(kind);
        vm.stopPrank();
    }

    /// @dev Opens a challenge of `kind` through `dispute` and settles it as lost, raising the kind's multiplier.
    function _lose(TestBondDispute dispute, BondEscrow.Kind kind) internal returns (uint256 id) {
        (id,) = _challenge(dispute, makeAddr("loser"), kind);
        dispute.settle(id, BondEscrow.Outcome.Lost);
    }
}
