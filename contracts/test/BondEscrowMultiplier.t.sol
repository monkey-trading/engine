// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {BondEscrow} from "../src/BondEscrow.sol";
import {Staking} from "../src/Staking.sol";
import {TestBondDispute} from "./mocks/TestBondDispute.sol";
import {BondEscrowTest} from "./helpers/BondEscrowTest.sol";

/// How each kind's multiplier doubles from the bond a lost or inconclusive challenge posted, so that each doubling
/// takes a loss of the bond at the level below it, how every such loss restarts its halving period, and its cap.
contract BondEscrowMultiplierTest is BondEscrowTest {
    address internal challenger = makeAddr("challenger");

    function setUp() public {
        _deployEscrow();
    }

    function test_TheMultiplierDoublesAfterEachLossAndHalvesBackAfterThirtyDaysWithNone() public {
        BondEscrow.Kind kind = BondEscrow.Kind.Replay;
        _lose(prices, kind);
        _lose(prices, kind);
        uint256 raised = block.timestamp;
        assertEq(escrow.multiplierOf(kind), 4);
        assertEq(escrow.bondOf(kind), 4 * REPLAY_BOND);

        vm.warp(raised + 30 days - 1);
        assertEq(escrow.multiplierOf(kind), 4);
        vm.warp(raised + 30 days);
        assertEq(escrow.multiplierOf(kind), 2);
        // A loss 20 days into the next period, of a bond posted at the halved multiplier, doubles it and restarts the
        // period.
        vm.warp(raised + 50 days);
        _lose(prices, kind);
        assertEq(escrow.multiplierOf(kind), 4);
        vm.warp(raised + 79 days);
        assertEq(escrow.multiplierOf(kind), 4);
        vm.warp(raised + 80 days);
        assertEq(escrow.multiplierOf(kind), 2);
        vm.warp(raised + 110 days);
        assertEq(escrow.multiplierOf(kind), 1);
        vm.warp(raised + 1_000 days);
        assertEq(escrow.bondOf(kind), REPLAY_BOND);
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Price), 1, "the other kinds keep their multipliers");
    }

    /// Challenges posted at once at the base bond raise the multiplier once when they all lose, not once each: twenty
    /// lost availability bonds of $5,000 leave the bond at $10,000, not $5.24B.
    function test_ChallengesOpenAtOnceRaiseTheMultiplierOnce() public {
        uint256[] memory ids = new uint256[](20);
        for (uint256 i = 0; i < 20; ++i) {
            (ids[i],) = _challenge(availability, challenger, BondEscrow.Kind.Availability);
        }
        for (uint256 i = 0; i < 20; ++i) {
            availability.settle(ids[i], i % 2 == 0 ? BondEscrow.Outcome.Lost : BondEscrow.Outcome.Inconclusive);
        }
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Availability), 2);
        assertEq(escrow.bondOf(BondEscrow.Kind.Availability), 2 * AVAILABILITY_BOND);
    }

    /// A loss of a bond posted below the multiplier in force funded no higher bond: it keeps the multiplier in force
    /// and, as every lost or inconclusive challenge does, restarts its halving period.
    function test_ALossBelowTheMultiplierInForceKeepsItAndRestartsItsPeriod() public {
        (uint256 old,) = _challenge(prices, challenger, BondEscrow.Kind.Price);
        _lose(prices, BondEscrow.Kind.Price);
        _lose(prices, BondEscrow.Kind.Price);
        uint256 raised = block.timestamp;
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Price), 4);

        vm.warp(raised + 29 days);
        vm.expectEmit(address(escrow));
        emit BondEscrow.MultiplierSet(BondEscrow.Kind.Price, 4, 4 * PRICE_BOND);
        assertEq(prices.settle(old, BondEscrow.Outcome.Lost), PRICE_BOND);
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Price), 4);
        vm.warp(raised + 30 days);
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Price), 4, "the old loss restarted the period");
        vm.warp(raised + 59 days - 1);
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Price), 4);
        vm.warp(raised + 59 days);
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Price), 2);
    }

    /// A loss of a bond posted at the multiplier in force, once others posted with it have raised it, holds that
    /// multiplier for another period from the loss.
    function test_ALossAtTheMultiplierInForceHoldsItForAnotherPeriod() public {
        (uint256 first,) = _challenge(prices, challenger, BondEscrow.Kind.Price);
        (uint256 second,) = _challenge(prices, challenger, BondEscrow.Kind.Price);
        prices.settle(first, BondEscrow.Outcome.Lost);
        uint256 raised = block.timestamp;
        vm.warp(raised + 20 days);
        vm.expectEmit(address(escrow));
        emit BondEscrow.MultiplierSet(BondEscrow.Kind.Price, 2, 2 * PRICE_BOND);
        prices.settle(second, BondEscrow.Outcome.Inconclusive);
        vm.warp(raised + 49 days);
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Price), 2);
        vm.warp(raised + 50 days);
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Price), 1);
    }

    /// A bond posted at a raised multiplier that has since halved back sets it from its own level when it loses: a
    /// bond posted at four times the base sets it to eight times.
    function test_ABondPostedBeforeTheMultiplierHalvedRaisesItFromItsOwnLevel() public {
        _lose(prices, BondEscrow.Kind.Replay);
        _lose(prices, BondEscrow.Kind.Replay);
        (uint256 id, uint256 amount) = _challenge(prices, challenger, BondEscrow.Kind.Replay);
        assertEq(amount, 4 * REPLAY_BOND);
        vm.warp(block.timestamp + 60 days);
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Replay), 1);
        prices.settle(id, BondEscrow.Outcome.Lost);
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Replay), 8);
    }

    /// A bond keeps the amount it was posted at, and an inconclusive one forfeits its share of that amount.
    function test_ABondKeepsWhatItWasPostedAt() public {
        (uint256 first,) = _challenge(prices, challenger, BondEscrow.Kind.Price);
        _lose(prices, BondEscrow.Kind.Price);
        assertEq(escrow.bondOf(BondEscrow.Kind.Price), 2 * PRICE_BOND);
        assertEq(prices.settle(first, BondEscrow.Outcome.Inconclusive), PRICE_BOND / 5);
        assertEq(escrow.claimable(challenger), PRICE_BOND - PRICE_BOND / 5);
        assertEq(escrow.bondOf(BondEscrow.Kind.Price), 2 * PRICE_BOND);
    }

    /// The multiplier stops at the cap the escrow was deployed with, and halves on the period it was deployed with.
    function test_TheMultiplierStopsAtItsCapAndHalvesOnItsPeriod() public {
        BondEscrow capped = new BondEscrow(usdc, address(standIn), 1, 1, 1, 10_000, 4, 7 days);
        TestBondDispute dispute = new TestBondDispute(Staking(address(0)), capped);
        standIn.name(address(dispute), true);
        for (uint256 i = 0; i < 5; ++i) {
            _loseIn(capped, dispute);
        }
        assertEq(capped.multiplierOf(BondEscrow.Kind.Price), 4);
        assertEq(capped.bondOf(BondEscrow.Kind.Price), 4);
        vm.warp(block.timestamp + 7 days - 1);
        assertEq(capped.multiplierOf(BondEscrow.Kind.Price), 4);
        vm.warp(block.timestamp + 1);
        assertEq(capped.multiplierOf(BondEscrow.Kind.Price), 2);
    }

    /// At the interim cap, losses at the bond in force take the price bond to eight times its base and no further.
    function test_TheInterimCapStopsTheBondAtEightTimesItsBase() public {
        for (uint256 i = 0; i < 5; ++i) {
            _lose(prices, BondEscrow.Kind.Price);
        }
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Price), 8);
        assertEq(escrow.bondOf(BondEscrow.Kind.Price), 200_000e6);
    }

    function test_TheMultiplierStopsAtTheMostAnyEscrowAllows() public {
        BondEscrow cheap = new BondEscrow(usdc, address(standIn), 1, 1, 1, 10_000, 1 << 64, HALVING);
        TestBondDispute dispute = new TestBondDispute(Staking(address(0)), cheap);
        standIn.name(address(dispute), true);
        for (uint256 i = 0; i < 66; ++i) {
            _loseIn(cheap, dispute);
        }
        assertEq(cheap.multiplierOf(BondEscrow.Kind.Price), 1 << 64);
        assertEq(cheap.bondOf(BondEscrow.Kind.Price), 1 << 64);
        vm.warp(block.timestamp + 30 days);
        assertEq(cheap.multiplierOf(BondEscrow.Kind.Price), 1 << 63);
    }

    /// @dev Posts the price bond in force in `other` through `dispute` from this contract, and settles it as lost.
    function _loseIn(BondEscrow other, TestBondDispute dispute) private {
        uint256 bond = other.bondOf(BondEscrow.Kind.Price);
        usdc.mint(address(this), bond);
        usdc.approve(address(dispute), bond);
        (uint256 id,) = dispute.challenge(BondEscrow.Kind.Price);
        dispute.settle(id, BondEscrow.Outcome.Lost);
    }
}
