// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";

import {BondEscrow} from "../../src/BondEscrow.sol";
import {PqVerifier} from "../../src/PqVerifier.sol";
import {Staking} from "../../src/Staking.sol";
import {DisputeVaultStandIn} from "../mocks/DisputeVaultStandIn.sol";
import {MockUSDC} from "../mocks/MockUSDC.sol";
import {TestBondDispute} from "../mocks/TestBondDispute.sol";

/// @notice An escrow at #1675's interim bonds over a stand-in vault that names two test dispute contracts, which
/// take no stake.
abstract contract BondEscrowTest is Test {
    /// #1675's interim bonds, in USDC base units, and the inconclusive forfeit.
    uint256 internal constant AVAILABILITY_BOND = 5_000e6;
    uint256 internal constant PRICE_BOND = 25_000e6;
    uint256 internal constant REPLAY_BOND = 25_000e6;
    uint256 internal constant FORFEIT_BPS = 2_000;

    MockUSDC internal usdc;
    DisputeVaultStandIn internal standIn;
    BondEscrow internal escrow;
    TestBondDispute internal availability;
    TestBondDispute internal prices;

    function _deployEscrow() internal {
        usdc = new MockUSDC();
        standIn = new DisputeVaultStandIn(makeAddr("stand-in signer"), PqVerifier(address(0)));
        escrow = new BondEscrow(usdc, address(standIn), AVAILABILITY_BOND, PRICE_BOND, REPLAY_BOND, FORFEIT_BPS);
        availability = _named();
        prices = _named();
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
