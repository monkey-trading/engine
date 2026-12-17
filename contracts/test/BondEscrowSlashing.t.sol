// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {BondEscrow} from "../src/BondEscrow.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {TestBondDispute} from "./mocks/TestBondDispute.sol";
import {SlashingTest} from "./helpers/SlashingTest.sol";

/// A dispute pays its winners only from what it slashed: the losing bond through the escrow, and stake through
/// `Staking`, which sends the MONKEY to the recipient the dispute names and leaves none in the escrow.
contract BondEscrowSlashingTest is SlashingTest {
    MockUSDC internal usdc;
    BondEscrow internal escrow;
    TestBondDispute internal dispute;
    address internal member = makeAddr("member");
    address internal challenger = makeAddr("challenger");
    uint256 internal constant BOND = 25_000e6;

    function setUp() public {
        _deploySlashing();
        usdc = new MockUSDC();
        escrow = new BondEscrow(usdc, address(standIn), 5_000e6, BOND, BOND, 2_000, 64, 30 days);
        dispute = new TestBondDispute(staking, escrow);
        standIn.name(address(dispute), true);
        _candidate(member, MIN_BOND + 1_000e18, 1);
    }

    /// An upheld challenge gets its bond back and the struck member's whole self-bond, slashed to it in MONKEY.
    function test_AnUpheldChallengeIsPaidTheStruckMembersSelfBondAndItsBond() public {
        uint256 id = _challenge();
        assertEq(dispute.slashBond(member, type(uint256).max, challenger), MIN_BOND);
        dispute.settle(id, BondEscrow.Outcome.Won);
        escrow.claim(challenger);

        assertEq(monkey.balanceOf(challenger), MIN_BOND);
        assertEq(usdc.balanceOf(challenger), BOND);
        assertEq(staking.lockedBond(member), 0);
        assertEq(monkey.balanceOf(address(escrow)), 0);
        assertEq(usdc.balanceOf(address(escrow)), 0);
    }

    /// A rejected challenge pays its bond to the winning voters, who also share the losing voter's slashed stake.
    function test_ARejectedChallengePaysTheWinnersFromItsBondAndTheLosersStake() public {
        address loser = makeAddr("losing voter");
        address[2] memory winners = [makeAddr("winner 0"), makeAddr("winner 1")];
        _stake(loser, 1_000e18);
        uint256 id = _challenge();
        dispute.reserve(loser, 1_000e18);

        dispute.settle(id, BondEscrow.Outcome.Lost);
        dispute.slash(loser, 60e18, winners[0]);
        dispute.slash(loser, 40e18, winners[1]);
        dispute.release(loser, 900e18);
        dispute.pay(id, winners[0], BOND * 3 / 5);
        dispute.pay(id, winners[1], BOND * 2 / 5);
        escrow.claim(winners[0]);
        escrow.claim(winners[1]);

        assertEq(usdc.balanceOf(winners[0]), 15_000e6);
        assertEq(usdc.balanceOf(winners[1]), 10_000e6);
        assertEq(monkey.balanceOf(winners[0]), 60e18);
        assertEq(monkey.balanceOf(winners[1]), 40e18);
        assertEq(staking.stakes(loser), 900e18);
        assertEq(usdc.balanceOf(challenger), 0);
        assertEq(usdc.balanceOf(address(escrow)), 0);
        assertEq(escrow.bondOf(BondEscrow.Kind.Price), 2 * BOND);
    }

    function _challenge() private returns (uint256 id) {
        usdc.mint(challenger, BOND);
        vm.startPrank(challenger);
        usdc.approve(address(dispute), BOND);
        (id,) = dispute.challenge(BondEscrow.Kind.Price);
        vm.stopPrank();
    }
}
