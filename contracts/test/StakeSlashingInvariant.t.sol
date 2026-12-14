// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";

import {MonkeyToken} from "../src/MonkeyToken.sol";
import {Staking} from "../src/Staking.sol";
import {TestDispute} from "./mocks/TestDispute.sol";
import {SlashingTest} from "./helpers/SlashingTest.sol";

/// @notice Random stakes, unstakes, delegations, reservations, releases and both kinds of slash among a few
/// stakers, two of them registered candidates with self-bonds, counting the mirrored events and what slashes
/// paid out.
contract SlashingHandler is Test {
    Staking internal staking;
    MonkeyToken internal monkey;
    address internal minter;
    TestDispute[2] internal disputes;
    address internal recipient;
    address[4] internal accounts;
    address[2] internal candidates;

    /// @notice `Staked`, `UnstakeCompleted` and `Slashed` events emitted.
    uint256 public mirrored;
    /// @notice MONKEY base units slashes sent to the recipient.
    uint256 public slashed;
    /// @notice Self-bond slashes that took other than the lesser of their amount and the lock, or did not
    /// shrink the lock by it.
    uint256 public partialBondSlashes;

    /// @dev Deploys the two dispute contracts it drives, which the test names in the stand-in vault.
    constructor(
        Staking staking_,
        address minter_,
        address recipient_,
        address[4] memory accounts_,
        address[2] memory candidates_
    ) {
        staking = staking_;
        monkey = MonkeyToken(address(staking_.monkey()));
        minter = minter_;
        disputes = [new TestDispute(staking_), new TestDispute(staking_)];
        recipient = recipient_;
        accounts = accounts_;
        candidates = candidates_;
    }

    function dispute(uint256 i) external view returns (TestDispute) {
        return disputes[i];
    }

    function stake(uint256 seed, uint256 amount) external {
        address account = accounts[seed % 4];
        amount = bound(amount, 1, 1e24);
        vm.prank(minter);
        monkey.mint(account, amount);
        vm.startPrank(account);
        monkey.approve(address(staking), amount);
        staking.stake(amount);
        vm.stopPrank();
        ++mirrored;
    }

    function startUnstake(uint256 seed, uint256 amount) external {
        address account = accounts[seed % 4];
        uint256 free = staking.stakes(account) - staking.lockedBond(account);
        if (free == 0) return;
        vm.prank(account);
        staking.startUnstake(bound(amount, 1, free));
    }

    function completeUnstake(uint256 seed) external {
        address account = accounts[seed % 4];
        (uint256 pending, uint256 claimableAt) = staking.unstakes(account);
        if (pending == 0) return;
        if (block.timestamp < claimableAt) vm.warp(claimableAt);
        uint256 staked = staking.stakes(account);
        uint256 held = staking.reserved(account);
        if (held > staked && held - staked >= pending) return;
        vm.prank(account);
        staking.completeUnstake();
        ++mirrored;
    }

    function delegate(uint256 seed, uint256 candidateSeed, uint256 amount) external {
        address account = accounts[seed % 4];
        uint256 undelegated = staking.stakes(account) - staking.delegatedStake(account);
        if (undelegated == 0) return;
        vm.prank(account);
        staking.delegate(candidates[candidateSeed % 2], bound(amount, 1, undelegated));
    }

    function reserve(uint256 disputeSeed, uint256 seed, uint256 amount) external {
        disputes[disputeSeed % 2].reserve(accounts[seed % 4], bound(amount, 0, 2e24));
    }

    function release(uint256 disputeSeed, uint256 seed, uint256 amount) external {
        TestDispute dispute = disputes[disputeSeed % 2];
        address account = accounts[seed % 4];
        uint256 own = staking.reservations(address(dispute), account);
        if (own == 0) return;
        dispute.release(account, bound(amount, 1, own));
    }

    function slash(uint256 disputeSeed, uint256 seed, uint256 amount) external {
        TestDispute dispute = disputes[disputeSeed % 2];
        address account = accounts[seed % 4];
        uint256 own = staking.reservations(address(dispute), account);
        if (own == 0) return;
        amount = bound(amount, 1, own);
        dispute.slash(account, amount, recipient);
        slashed += amount;
        ++mirrored;
    }

    function slashBond(uint256 disputeSeed, uint256 seed, uint256 amount) external {
        address member = candidates[seed % 2];
        uint256 locked = staking.lockedBond(member);
        // Half the calls take the whole lock, as a proven equivocation does.
        amount = amount % 2 == 0 ? type(uint256).max : bound(amount, 0, locked + 1);
        uint256 taken = disputes[disputeSeed % 2].slashBond(member, amount, recipient);
        uint256 expected = amount < locked ? amount : locked;
        if (taken != expected || staking.lockedBond(member) != locked - expected) ++partialBondSlashes;
        if (taken == 0) return;
        slashed += taken;
        ++mirrored;
    }

    function warp(uint256 by) external {
        vm.warp(block.timestamp + bound(by, 1, 20 days));
        vm.roll(block.number + 1);
    }
}

/// @notice Whatever reserves and slashes, `Staking`'s totals, delegations, votes, self-bond locks and
/// reservations stay consistent, it holds exactly what is staked and unstaking, and it counts every mirrored
/// event once.
contract StakeSlashingInvariantTest is SlashingTest {
    SlashingHandler internal handler;
    address[4] internal accounts;
    address[2] internal candidates;
    TestDispute[2] internal disputes;

    function setUp() public {
        _deploySlashing();
        candidates = [makeAddr("candidate 0"), makeAddr("candidate 1")];
        accounts = [candidates[0], candidates[1], makeAddr("staker 0"), makeAddr("staker 1")];
        _candidate(candidates[0], MIN_BOND, 1);
        _candidate(candidates[1], 2 * MIN_BOND, 2);
        handler = new SlashingHandler(staking, address(minter), recipient, accounts, candidates);
        disputes = [handler.dispute(0), handler.dispute(1)];
        standIn.name(address(disputes[0]), true);
        standIn.name(address(disputes[1]), true);
        targetContract(address(handler));
    }

    function invariant_TotalsAreTheSumOfTheAccounts() public view {
        uint256 staked;
        uint256 unstaking;
        for (uint256 i = 0; i < 4; ++i) {
            staked += staking.stakes(accounts[i]);
            (uint256 pending,) = staking.unstakes(accounts[i]);
            unstaking += pending;
        }
        assertEq(staking.totalStaked(), staked);
        assertEq(staking.totalUnstaking(), unstaking);
        assertEq(monkey.balanceOf(address(staking)), staked + unstaking);
        assertEq(monkey.balanceOf(recipient), handler.slashed());
    }

    function invariant_DelegationsAndVotesStayConsistent() public view {
        uint256 delegated;
        for (uint256 i = 0; i < 4; ++i) {
            address account = accounts[i];
            uint256 own = staking.delegatedTo(account, candidates[0]) + staking.delegatedTo(account, candidates[1]);
            assertEq(staking.delegatedStake(account), own);
            assertLe(own, staking.stakes(account));
            delegated += own;
        }
        assertEq(staking.votes(candidates[0]) + staking.votes(candidates[1]), delegated);
    }

    function invariant_ALockNeverExceedsTheStake() public view {
        for (uint256 i = 0; i < 4; ++i) {
            assertLe(staking.lockedBond(accounts[i]), staking.stakes(accounts[i]));
        }
        assertEq(handler.partialBondSlashes(), 0);
    }

    function invariant_ReservationsAreSummedAndCovered() public view {
        for (uint256 i = 0; i < 4; ++i) {
            address account = accounts[i];
            uint256 held = staking.reservations(address(disputes[0]), account)
                + staking.reservations(address(disputes[1]), account);
            assertEq(staking.reserved(account), held);
            (uint256 pending,) = staking.unstakes(account);
            assertLe(held, staking.stakes(account) + pending);
        }
    }

    /// The setup's two candidates' stakes are two mirrored events; the handler counts from there.
    function invariant_EveryMirroredEventIsCountedOnce() public view {
        assertEq(staking.inputCount(), handler.mirrored() + 2);
    }
}
