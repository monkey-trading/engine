// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Vm} from "forge-std/Vm.sol";

import {BondBurn} from "../src/BondBurn.sol";
import {BondEscrow} from "../src/BondEscrow.sol";
import {PriceVote} from "../src/PriceVote.sol";
import {Vault} from "../src/Vault.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {newVault} from "./helpers/CheckpointSigning.sol";
import {PriceVoteTest} from "./helpers/PriceVoteTest.sol";
import {BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";

/// The vote's rule sets, which the vault's timelock sets within the constructor's bounds, each under a new version that
/// the challenges opened from then record; the constructor's terms and bounds; and the gas of a vote's steps.
contract PriceVoteRulesTest is PriceVoteTest {
    // ── Rule sets ──

    function test_theFirstRulesAreVersionOneAndTheTermsAndBoundsAreReadable() public view {
        assertEq(priceVote.rulesVersion(), 1);
        assertEq(abi.encode(priceVote.rulesOf(1)), abi.encode(_rules()));
        assertEq(abi.encode(priceVote.terms()), abi.encode(_terms()));
        assertEq(abi.encode(priceVote.ruleBounds()), abi.encode(_bounds()));
    }

    function test_theConstructorAnnouncesTheFirstRules() public {
        PriceVote.Rules memory rules = _rules();
        vm.expectEmit();
        emit PriceVote.RulesSet(1, rules.window, rules.toleranceBps);
        new PriceVote(vault, escrow, _terms(), _bounds(), rules, BOND_BURN_BPS);
    }

    /// @notice The timelock sets a new version; a challenge records the version in force when it opens and keeps it.
    function test_theTimelockSetsANewVersionWhichChallengesOpenedFromThenRecord() public {
        uint256 before = _postAndChallenge(10);
        PriceVote.Rules memory rules = _rules();
        (rules.window, rules.toleranceBps[7]) = (60, 25);
        vm.recordLogs();
        _govern(address(priceVote), abi.encodeCall(PriceVote.setRules, (rules)));
        Vm.Log[] memory logs = vm.getRecordedLogs();
        bool announced;
        for (uint256 i; i < logs.length; ++i) {
            if (logs[i].emitter == address(priceVote)) {
                assertEq(logs[i].topics[0], PriceVote.RulesSet.selector);
                assertEq(logs[i].topics[1], bytes32(uint256(2)));
                assertEq(logs[i].data, abi.encode(uint32(60), rules.toleranceBps));
                announced = true;
            }
        }
        assertTrue(announced, "RulesSet");
        assertEq(priceVote.rulesVersion(), 2);
        assertEq(abi.encode(priceVote.rulesOf(2)), abi.encode(rules));
        assertEq(abi.encode(priceVote.rulesOf(1)), abi.encode(_rules()), "the first set is kept");
        _nextBlock();
        uint256 afterwards = _postAndChallenge(20);
        assertEq(priceVote.challengeOf(before).rulesVersion, 1);
        assertEq(priceVote.challengeOf(afterwards).rulesVersion, 2);
    }

    /// @notice A challenger reads rule set version 1, then the timelock's version 2 lands before the challenger's
    /// challenge. The contract rejects the challenge, and the challenger keeps its USDC. A challenge that specifies
    /// version 2 opens, and version 2 judges it.
    function test_aChallengeIsRejectedWhenItsRuleSetIsNoLongerCurrent() public {
        _post(10);
        PriceVote.Quote memory quote = _quote(10);
        (uint256 rules, uint256 bond) = _current();
        assertEq(rules, 1);
        PriceVote.Rules memory wider = _rules();
        wider.toleranceBps[7] = 50;
        vm.prank(address(governance));
        priceVote.setRules(wider);
        uint256 balance = usdc.balanceOf(challenger);
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.RulesChanged.selector, 1, 2));
        priceVote.challenge(10, quote, rules, bond);
        assertEq(usdc.balanceOf(challenger), balance, "the challenger keeps its USDC");
        assertEq(priceVote.challengeCount(), 0, "nothing opened");
        assertEq(holds.holdsAt(10), 0, "nothing held");
        vm.prank(challenger);
        uint256 id = priceVote.challenge(10, quote, 2, bond);
        assertEq(priceVote.challengeOf(id).rulesVersion, 2);
    }

    /// @notice A set at the bounds' edges is taken.
    function test_aRuleSetAtTheBoundsIsTaken() public {
        PriceVote.Rules memory rules;
        rules.window = 300;
        for (uint256 i; i < 8; ++i) {
            rules.toleranceBps[i] = i % 2 == 0 ? 1 : 500;
        }
        vm.prank(address(governance));
        priceVote.setRules(rules);
        rules.window = 1;
        vm.prank(address(governance));
        priceVote.setRules(rules);
        assertEq(priceVote.rulesVersion(), 3);
    }

    function test_onlyTheTimelockSetsRules() public {
        PriceVote.Rules memory rules = _rules();
        vm.prank(multisig);
        vm.expectRevert(PriceVote.NotTimelock.selector);
        priceVote.setRules(rules);
    }

    function test_aRuleSetOutsideTheBoundsIsRefused() public {
        PriceVote.Rules memory rules = _rules();
        rules.window = 0;
        _expectRefusedRules(rules, abi.encodeWithSelector(PriceVote.InvalidWindow.selector, uint32(0)));
        rules.window = 301;
        _expectRefusedRules(rules, abi.encodeWithSelector(PriceVote.InvalidWindow.selector, uint32(301)));
        rules = _rules();
        rules.toleranceBps[3] = 0;
        _expectRefusedRules(rules, abi.encodeWithSelector(PriceVote.InvalidTolerance.selector, 3, uint16(0)));
        rules.toleranceBps[3] = 10;
        rules.toleranceBps[7] = 501;
        _expectRefusedRules(rules, abi.encodeWithSelector(PriceVote.InvalidTolerance.selector, 7, uint16(501)));
        assertEq(priceVote.rulesVersion(), 1);
    }

    function test_rulesOfRefusesAVersionNotSet() public {
        vm.expectRevert(abi.encodeWithSelector(PriceVote.UnknownRules.selector, 0));
        priceVote.rulesOf(0);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.UnknownRules.selector, 2));
        priceVote.rulesOf(2);
    }

    // ── Gas ──

    /// @notice Each step of a rejected vote, with the gas it takes recorded in `snapshots/PriceVote.json`.
    function test_theGasOfEachStepOfAVote() public {
        _post(10);
        PriceVote.Quote memory quote = _quote(10);
        (uint256 rules, uint256 bond) = _current();
        vm.prank(challenger);
        uint256 before = gasleft();
        uint256 id = priceVote.challenge(10, quote, rules, bond);
        vm.snapshotValue("PriceVote", "challenge", before - gasleft());
        bytes32 commitment = priceVote.commitmentOf(id, ann, INSIDE, _salt(id, ann));
        vm.prank(ann);
        before = gasleft();
        priceVote.commit(id, commitment);
        vm.snapshotValue("PriceVote", "commit", before - gasleft());
        _commit(id, ben, OUTSIDE);
        _toReveal(id);
        vm.prank(ann);
        before = gasleft();
        priceVote.reveal(id, INSIDE, _salt(id, ann));
        vm.snapshotValue("PriceVote", "reveal", before - gasleft());
        _toEnd(id);
        before = gasleft();
        priceVote.resolve(id);
        vm.snapshotValue("PriceVote", "resolveRejected", before - gasleft());
        before = gasleft();
        priceVote.settle(id, ben);
        vm.snapshotValue("PriceVote", "settleSilent", before - gasleft());
        vm.prank(ann);
        before = gasleft();
        priceVote.claim(id);
        vm.snapshotValue("PriceVote", "claimSettlingTheCaller", before - gasleft());
        assertEq(uint8(priceVote.challengeOf(id).outcome), uint8(PriceVote.Outcome.Rejected));
    }

    // ── Deployment ──

    // Each refused deployment ends its test: a test's contract creations run through `vm.deployCode`, whose revert
    // ends the test, so nothing after an expected refusal of one would run.

    function test_theConstructorRefusesACommitPeriodUnderAMinute() public {
        PriceVote.Terms memory terms = _terms();
        terms.commit = 59;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidCommitPeriod.selector, uint64(59)));
        new PriceVote(vault, escrow, terms, _bounds(), _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorRefusesACommitPeriodOverSevenDays() public {
        PriceVote.Terms memory terms = _terms();
        terms.commit = 7 days + 1;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidCommitPeriod.selector, uint64(7 days + 1)));
        new PriceVote(vault, escrow, terms, _bounds(), _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorRefusesARevealPeriodUnderAMinute() public {
        PriceVote.Terms memory terms = _terms();
        terms.reveal = 59;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidRevealPeriod.selector, uint64(59)));
        new PriceVote(vault, escrow, terms, _bounds(), _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorRefusesARevealPeriodOverSevenDays() public {
        PriceVote.Terms memory terms = _terms();
        terms.reveal = 7 days + 1;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidRevealPeriod.selector, uint64(7 days + 1)));
        new PriceVote(vault, escrow, terms, _bounds(), _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorRefusesAQuorumOfZero() public {
        PriceVote.Terms memory terms = _terms();
        terms.quorumBps = 0;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidQuorum.selector, uint16(0)));
        new PriceVote(vault, escrow, terms, _bounds(), _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorRefusesAQuorumOverTheWhole() public {
        PriceVote.Terms memory terms = _terms();
        terms.quorumBps = 10_001;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidQuorum.selector, uint16(10_001)));
        new PriceVote(vault, escrow, terms, _bounds(), _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorRefusesASlashUnderTheUnrevealedSlash() public {
        PriceVote.Terms memory terms = _terms();
        terms.slashBps = 99;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidSlash.selector, uint16(99)));
        new PriceVote(vault, escrow, terms, _bounds(), _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorRefusesASlashOverHalf() public {
        PriceVote.Terms memory terms = _terms();
        terms.slashBps = 5_001;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidSlash.selector, uint16(5_001)));
        new PriceVote(vault, escrow, terms, _bounds(), _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorRefusesAMinimumWindowOfZero() public {
        PriceVote.RuleBounds memory bounds = _bounds();
        bounds.minWindow = 0;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidWindowBounds.selector, uint32(0), uint32(300)));
        new PriceVote(vault, escrow, _terms(), bounds, _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorRefusesAMinimumWindowAboveTheMaximum() public {
        PriceVote.RuleBounds memory bounds = _bounds();
        bounds.minWindow = 301;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidWindowBounds.selector, uint32(301), uint32(300)));
        new PriceVote(vault, escrow, _terms(), bounds, _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorRefusesAMaximumWindowOverAnHour() public {
        PriceVote.RuleBounds memory bounds = _bounds();
        bounds.maxWindow = 1 hours + 1;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidWindowBounds.selector, uint32(1), uint32(1 hours + 1)));
        new PriceVote(vault, escrow, _terms(), bounds, _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorRefusesAToleranceBoundOfZero() public {
        PriceVote.RuleBounds memory bounds = _bounds();
        bounds.maxToleranceBps = 0;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidToleranceBound.selector, uint16(0)));
        new PriceVote(vault, escrow, _terms(), bounds, _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorRefusesAToleranceBoundOverTheWhole() public {
        PriceVote.RuleBounds memory bounds = _bounds();
        bounds.maxToleranceBps = 10_001;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidToleranceBound.selector, uint16(10_001)));
        new PriceVote(vault, escrow, _terms(), bounds, _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorRefusesFirstRulesWithAWindowOutsideTheBounds() public {
        PriceVote.Rules memory rules = _rules();
        rules.window = 301;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidWindow.selector, uint32(301)));
        new PriceVote(vault, escrow, _terms(), _bounds(), rules, BOND_BURN_BPS);
    }

    function test_theConstructorRefusesFirstRulesWithAToleranceOfZero() public {
        PriceVote.Rules memory rules = _rules();
        rules.toleranceBps[0] = 0;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidTolerance.selector, 0, uint16(0)));
        new PriceVote(vault, escrow, _terms(), _bounds(), rules, BOND_BURN_BPS);
    }

    function test_theConstructorRefusesFirstRulesWithAToleranceOverItsBound() public {
        PriceVote.Rules memory rules = _rules();
        rules.toleranceBps[7] = 501;
        vm.expectRevert(abi.encodeWithSelector(PriceVote.InvalidTolerance.selector, 7, uint16(501)));
        new PriceVote(vault, escrow, _terms(), _bounds(), rules, BOND_BURN_BPS);
    }

    function test_theConstructorRefusesAnotherVaultsEscrow() public {
        BondEscrow foreign = new BondEscrow(usdc, makeAddr("another vault"), 1, 1, 1, 2_000, 8, 30 days);
        vm.expectRevert(PriceVote.WrongVault.selector);
        new PriceVote(vault, foreign, _terms(), _bounds(), _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorRefusesAnEscrowOfAnotherToken() public {
        BondEscrow foreign = new BondEscrow(new MockUSDC(), address(vault), 1, 1, 1, 2_000, 8, 30 days);
        vm.expectRevert(PriceVote.WrongVault.selector);
        new PriceVote(vault, foreign, _terms(), _bounds(), _rules(), BOND_BURN_BPS);
    }

    function test_theConstructorTakesABurnShareFromOneToOneShortOfTheWhole() public {
        assertEq(priceVote.bondBurnBps(), BOND_BURN_BPS);
        assertEq(new PriceVote(vault, escrow, _terms(), _bounds(), _rules(), 1).bondBurnBps(), 1);
        assertEq(new PriceVote(vault, escrow, _terms(), _bounds(), _rules(), 9_999).bondBurnBps(), 9_999);
    }

    function test_theConstructorRefusesABurnShareOfZero() public {
        vm.expectRevert(abi.encodeWithSelector(BondBurn.InvalidBondBurn.selector, 0));
        new PriceVote(vault, escrow, _terms(), _bounds(), _rules(), 0);
    }

    function test_theConstructorRefusesABurnShareOfTheWholeBond() public {
        vm.expectRevert(abi.encodeWithSelector(BondBurn.InvalidBondBurn.selector, 10_000));
        new PriceVote(vault, escrow, _terms(), _bounds(), _rules(), 10_000);
    }

    function test_theConstructorRefusesAVaultWithNoHolds() public {
        Vault bare = newVault(
            usdc,
            vm.addr(ENCLAVE_KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER
        );
        BondEscrow bareEscrow = new BondEscrow(usdc, address(bare), 1, 1, 1, 2_000, 8, 30 days);
        vm.expectRevert(PriceVote.NoHolds.selector);
        new PriceVote(bare, bareEscrow, _terms(), _bounds(), _rules(), BOND_BURN_BPS);
    }

    // ── Helpers ──

    function _expectRefusedRules(PriceVote.Rules memory rules, bytes memory refusal) internal {
        vm.prank(address(governance));
        vm.expectRevert(refusal);
        priceVote.setRules(rules);
    }
}
