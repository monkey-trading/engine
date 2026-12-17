// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {BondEscrow} from "../src/BondEscrow.sol";
import {Staking} from "../src/Staking.sol";
import {TestBondDispute} from "./mocks/TestBondDispute.sol";
import {BondEscrowTest} from "./helpers/BondEscrowTest.sol";

/// A settlement splits a bond exactly, and a kind's multiplier doubles at each loss and halves at each 30 days
/// without one, whatever the bonds, shares and timings.
contract BondEscrowFuzzTest is BondEscrowTest {
    address internal challenger = makeAddr("challenger");

    function setUp() public {
        _deployEscrow();
    }

    /// What a bond returns and forfeits sums to what it holds: all of it returned when won, all forfeited when lost,
    /// and when inconclusive its share rounded up forfeited and the rest returned.
    function testFuzz_ASettlementSplitsTheBondExactly(uint256 base, uint256 bps, uint8 outcomeSeed) public {
        base = bound(base, 1, type(uint256).max >> 64);
        bps = bound(bps, 1, 10_000);
        BondEscrow.Outcome outcome = BondEscrow.Outcome(outcomeSeed % 3);
        escrow = new BondEscrow(usdc, address(standIn), base, base, base, bps);
        TestBondDispute dispute = new TestBondDispute(Staking(address(0)), escrow);
        standIn.name(address(dispute), true);
        (uint256 id, uint256 amount) = _challenge(dispute, challenger, BondEscrow.Kind.Replay);
        assertEq(amount, base);

        uint256 forfeited = dispute.settle(id, outcome);
        uint256 returned = escrow.claimable(challenger);
        assertEq(returned + forfeited, amount);
        if (outcome == BondEscrow.Outcome.Won) assertEq(forfeited, 0);
        if (outcome == BondEscrow.Outcome.Lost) assertEq(forfeited, amount);
        if (outcome == BondEscrow.Outcome.Inconclusive) {
            // The least amount whose bps of BPS covers the share: the share rounded up.
            assertGe(forfeited * 10_000, amount * bps);
            assertLt((forfeited - 1) * 10_000, amount * bps);
        }
        (,,,,, uint256 unpaid) = escrow.bonds(id);
        assertEq(unpaid, forfeited);
        assertEq(usdc.balanceOf(address(escrow)), amount);
    }

    /// Over losses at random times, each loss doubles the multiplier in force (to at most 2^64), and between losses
    /// the multiplier is the one the last loss set, halved for each whole 30 days since it.
    function testFuzz_TheMultiplierDoublesAtEachLossAndHalvesEveryThirtyDaysWithNone(
        uint32[12] calldata gaps,
        bool[12] calldata losses
    ) public {
        BondEscrow.Kind kind = BondEscrow.Kind.Availability;
        uint256 set = 1;
        uint256 setAt = block.timestamp;
        for (uint256 i = 0; i < 12; ++i) {
            vm.warp(block.timestamp + bound(gaps[i], 0, 200 days));
            uint256 halvings = (block.timestamp - setAt) / 30 days;
            uint256 expected = halvings >= 64 ? 1 : set >> halvings;
            if (expected == 0) expected = 1;
            assertEq(escrow.multiplierOf(kind), expected);
            assertEq(escrow.bondOf(kind), AVAILABILITY_BOND * expected);
            if (losses[i]) {
                _lose(availability, kind);
                set = expected << 1;
                setAt = block.timestamp;
                assertEq(escrow.multiplierOf(kind), set);
            }
        }
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Price), 1, "the other kinds keep their multipliers");
    }
}
