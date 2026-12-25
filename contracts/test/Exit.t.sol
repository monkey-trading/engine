// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {TimelockController} from "@openzeppelin-contracts/governance/TimelockController.sol";

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {ExitVerifier} from "../src/ExitVerifier.sol";
import {MonkeyMinter} from "../src/MonkeyMinter.sol";
import {Vault} from "../src/Vault.sol";
import {ExitTest} from "./helpers/ExitTest.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {checkpointTerms, nextCheckpoint, signCheckpoint} from "./helpers/CheckpointSigning.sol";

/// The exit against the last posted root: when it may start, what it stops, and how claims,
/// refunds and the house remainder are paid. Roots are trees `test/helpers/TreeBuilder.sol` builds.
contract ExitTestCases is ExitTest {
    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");
    address internal funder = makeAddr("funder");
    address internal carol = makeAddr("carol");
    MonkeyMinter internal minter;

    function testRefusesAnExitScheduleThatCouldTripBeforeGovernanceOrNeverRefuseDeposits() public {
        uint64 delay = uint64(GOVERNANCE_DELAY);
        vm.expectRevert(Vault.InvalidExitSchedule.selector);
        new Vault(
            usdc,
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            delay,
            WINDOW,
            STALE,
            checkpointTerms(),
            new address[](0)
        );
        vm.expectRevert(Vault.InvalidExitSchedule.selector);
        new Vault(
            usdc,
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            PERIOD,
            0,
            STALE,
            checkpointTerms(),
            new address[](0)
        );
        vm.expectRevert(Vault.InvalidExitSchedule.selector);
        new Vault(
            usdc,
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            PERIOD,
            WINDOW,
            0,
            checkpointTerms(),
            new address[](0)
        );
        vm.expectRevert(Vault.InvalidExitSchedule.selector);
        new Vault(
            usdc,
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            PERIOD,
            WINDOW,
            PERIOD + 1,
            checkpointTerms(),
            new address[](0)
        );
        new Vault(
            usdc,
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            delay + 1,
            WINDOW,
            delay + 1,
            checkpointTerms(),
            new address[](0)
        );
    }

    function testTheExitStartsOnlyOnceNoCheckpointHasBeenPostedForTheExitPeriod() public {
        ExitVerifier.ExitTerms memory terms = _addTerms(0, 0, 0);
        _post();
        bytes32[] memory siblings = _siblings(keccak256(abi.encodePacked(uint8(24))));
        uint256 due = uint256(vault.lastCheckpointAt()) + PERIOD;
        vm.warp(due - 1);
        vm.expectRevert(abi.encodeWithSelector(Vault.ExitNotDue.selector, due));
        vault.startExit(terms, siblings);

        // A checkpoint posted in time restarts the period once its challenge window has passed (`_post`).
        _post();
        vm.expectRevert(abi.encodeWithSelector(Vault.ExitNotDue.selector, due - 1 + PERIOD));
        vault.startExit(terms, siblings);
        vm.warp(due - 1 + PERIOD);
        vm.prank(makeAddr("anyone"));
        vault.startExit(terms, siblings);
        assertEq(vault.exitStartedAt(), block.timestamp);
        vm.expectRevert(Vault.ExitActive.selector);
        vault.startExit(terms, siblings);
    }

    function testTheExitTermsMustProveAgainstTheLatestRoot() public {
        _addTerms(2, 5 * UNIT, 0);
        _post();
        vm.warp(block.timestamp + PERIOD);
        bytes32[] memory siblings = _siblings(keccak256(abi.encodePacked(uint8(24))));
        vm.expectRevert(Vault.InvalidExitProof.selector);
        vault.startExit(ExitVerifier.ExitTerms(3, 0, 5 * UNIT, 0, 0, 0, new uint64[](0)), siblings);
        vault.startExit(ExitVerifier.ExitTerms(2, 0, 5 * UNIT, 0, 0, 0, new uint64[](0)), siblings);
    }

    function testTheExitPermanentlyStopsSignedPathsAndDeposits() public {
        _deposit(funder, alice, 100e6);
        _addTerms(1, 0, 0);
        _addAccount(alice, 100e6 * UNIT);
        _post();
        _startExit(ExitVerifier.ExitTerms(1, 0, 0, 0, 0, 0, new uint64[](0)));

        CheckpointStore store = vault.checkpointStore();
        CheckpointStore.Checkpoint memory checkpoint = nextCheckpoint(vault, seq + 1, bytes32(uint256(1)));
        bytes memory signature = signCheckpoint(address(vault), checkpoint, KEY);
        vm.expectRevert(CheckpointStore.ExitActive.selector);
        store.postCheckpoint(checkpoint, signature, "");
        Vault.Withdrawal memory withdrawal = Vault.Withdrawal(alice, 1e6, 1, 1, 1, 0, 86400);
        vm.expectRevert(Vault.ExitActive.selector);
        vault.withdraw(withdrawal, seq, new bytes32[](0), "", "");
        vm.expectRevert(Vault.ExitActive.selector);
        vault.claimDistribution(alice, 1, seq, new bytes32[](0));
        usdc.mint(funder, 10e6);
        vm.startPrank(funder);
        usdc.approve(address(vault), 10e6);
        vm.expectRevert(Vault.CheckpointsStale.selector);
        vault.deposit(10e6);
        vm.expectRevert(Vault.CheckpointsStale.selector);
        vault.depositToHouse(10e6);
        vm.stopPrank();
        vm.expectRevert(Vault.CheckpointsStale.selector);
        vault.bookSurplus();
    }

    function testDepositsAreRefusedOnceCheckpointsAreStaleUntilTheNextOne() public {
        vm.warp(block.timestamp + STALE - 1);
        _deposit(funder, alice, 10e6);
        vm.warp(block.timestamp + 1);
        assertTrue(vault.checkpointsStale());
        usdc.mint(funder, 10e6);
        vm.prank(funder);
        usdc.approve(address(vault), 10e6);
        vm.prank(funder);
        vm.expectRevert(Vault.CheckpointsStale.selector);
        vault.depositFor(alice, 10e6);
        _addTerms(0, 0, 0);
        _post();
        assertFalse(vault.checkpointsStale());
        _deposit(funder, alice, 10e6);
    }

    function testAnAccountRegistersItsEquityOnceAndIsPaidAfterTheWindowWhoeverRelays() public {
        _deposit(funder, alice, 300e6);
        ExitVerifier.ExitTerms memory terms = _addTerms(1, 0, 0, 0, 0, 300e6 * UNIT, new uint64[](0));
        ExitVerifier.AccountState memory state = _addAccount(alice, 250e6 * UNIT + 999);
        _post();
        _startExit(terms);
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        state = _withAccountProof(alice, state);
        vm.expectEmit(address(vault));
        emit Vault.ExitClaimRegistered(alice, 250e6);
        vm.prank(makeAddr("relayer"));
        vault.registerExit(alice, state, positions, markets);
        vm.expectRevert(ExitVerifier.AlreadyRegistered.selector);
        vault.registerExit(alice, state, positions, markets);

        vm.expectRevert(abi.encodeWithSelector(Vault.ClaimWindowOpen.selector, block.timestamp + WINDOW));
        vault.claimExit(alice);
        vm.warp(block.timestamp + WINDOW);
        vm.expectRevert(Vault.ClaimWindowClosed.selector);
        vault.registerExit(bob, state, positions, markets);
        vm.prank(makeAddr("relayer"));
        assertEq(vault.claimExit(alice), 250e6);
        assertEq(usdc.balanceOf(alice), 250e6);
        vm.expectRevert(Vault.NoExitClaim.selector);
        vault.claimExit(alice);
        assertEq(vault.houseRemainder(), 50e6);
    }

    function testAForgedBalanceOrAnotherAccountsLeafRegistersNothing() public {
        ExitVerifier.ExitTerms memory terms = _addTerms(0, 0, 0);
        ExitVerifier.AccountState memory state = _addAccount(alice, 10e6 * UNIT);
        _post();
        _startExit(terms);
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        state = _withAccountProof(alice, state);
        vm.expectRevert(ExitVerifier.InvalidAccountProof.selector);
        vault.registerExit(bob, state, positions, markets);
        state.balance += 1;
        vm.expectRevert(ExitVerifier.InvalidAccountProof.selector);
        vault.registerExit(alice, state, positions, markets);
        state.balance -= 1;
        state.openPositions = 1;
        vm.expectRevert(ExitVerifier.InvalidAccountProof.selector);
        vault.registerExit(alice, state, positions, markets);
        assertFalse(vault.exitVerifier().exitRegistered(alice));
    }

    function testEveryPositionMustBeProvenSoNoLosingOneCanBeLeftOut() public {
        // A winner in market 1 (+50) and a loser in market 2 (-80) on a balance of 100.
        ExitVerifier.ExitTerms memory terms = _addTerms(0, 0, 0);
        ExitVerifier.AccountState memory state;
        state.balance = 100e6 * UNIT;
        state.openPositions = 2;
        _leaf(_accountKey(alice), _accountHash(state));
        ExitVerifier.PositionState[] memory both = new ExitVerifier.PositionState[](2);
        ExitVerifier.MarketState[] memory marks = new ExitVerifier.MarketState[](2);
        for (uint256 i; i < 2; ++i) {
            uint32 market = uint32(i + 1);
            both[i] = ExitVerifier.PositionState(market, 1e9, 100e9, new bytes32[](0));
            _leaf(
                keccak256(abi.encodePacked(uint8(7), alice, market)), keccak256(abi.encode(int128(1e9), int128(100e9)))
            );
            marks[i].market = market;
            marks[i].marked = true;
            marks[i].mark = i == 0 ? int128(150e9) : int128(20e9);
            _leaf(keccak256(abi.encodePacked(uint8(2), market)), _usdMarketHash(marks[i].mark));
        }
        bytes32 root = _post();
        state = _withAccountProof(alice, state);
        for (uint256 i; i < 2; ++i) {
            both[i].siblings = _siblings(keccak256(abi.encodePacked(uint8(7), alice, uint32(i + 1))));
            marks[i].siblings = _siblings(keccak256(abi.encodePacked(uint8(2), uint32(i + 1))));
        }
        ExitVerifier verifier = vault.exitVerifier();
        // The verifier registers claims for the vault alone.
        vm.startPrank(address(vault));

        ExitVerifier.PositionState[] memory winner = new ExitVerifier.PositionState[](1);
        ExitVerifier.MarketState[] memory winnerMark = new ExitVerifier.MarketState[](1);
        (winner[0], winnerMark[0]) = (both[0], marks[0]);
        vm.expectRevert(ExitVerifier.InvalidAccountProof.selector);
        verifier.accountClaim(root, alice, state, winner, winnerMark);
        ExitVerifier.PositionState[] memory twice = new ExitVerifier.PositionState[](2);
        ExitVerifier.MarketState[] memory twiceMarks = new ExitVerifier.MarketState[](2);
        (twice[0], twice[1], twiceMarks[0], twiceMarks[1]) = (both[0], both[0], marks[0], marks[0]);
        vm.expectRevert(ExitVerifier.InvalidAccountProof.selector);
        verifier.accountClaim(root, alice, state, twice, twiceMarks);
        (twice[0], twice[1], twiceMarks[0], twiceMarks[1]) = (both[1], both[0], marks[1], marks[0]);
        vm.expectRevert(ExitVerifier.InvalidAccountProof.selector);
        verifier.accountClaim(root, alice, state, twice, twiceMarks);
        (twiceMarks[0], twiceMarks[1]) = (marks[0], marks[0]);
        vm.expectRevert(ExitVerifier.InvalidAccountProof.selector);
        verifier.accountClaim(root, alice, state, both, twiceMarks);
        vm.stopPrank();
        ExitVerifier.ReceiptLeaf[] memory none = new ExitVerifier.ReceiptLeaf[](0);
        vm.expectRevert(ExitVerifier.InvalidAccountProof.selector);
        verifier.previewClaim(root, alice, state, winner, winnerMark, none);
        assertEq(verifier.previewClaim(root, alice, state, both, marks, none), 70e6);

        _startExit(terms);
        vault.registerExit(alice, state, both, marks);
        assertEq(vault.exitClaims(alice), 70e6);
    }

    function testUnpaidApprovalsAndQueuedRemaindersAddToTheClaimOnceAndPaidOnesNever() public {
        _deposit(funder, alice, 1_000e6);
        ExitVerifier.ExitTerms memory terms = _addTerms(1, 0, 0, 0, 0, 1_000e6 * UNIT, new uint64[](0));
        ExitVerifier.AccountState memory state = _addAccount(alice, -5 * UNIT);
        ExitVerifier.Approval memory unpaid = _addApproval(alice, 40e6, 2);
        ExitVerifier.QueuedWithdrawal memory queued = _addQueued(alice, 60e6 * UNIT, 9);
        _post();
        _startExit(terms);
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        vault.registerExit(alice, _withAccountProof(alice, state), positions, markets);
        assertEq(vault.exitClaims(alice), 0, "a negative equity claims nothing");

        bytes32[] memory approvalProof = _siblings(keccak256(abi.encodePacked(uint8(32), alice, uint64(2))));
        ExitVerifier.Approval memory forged = ExitVerifier.Approval(alice, 41e6, 2, 1);
        vm.expectRevert(Vault.InvalidApprovalProof.selector);
        vault.registerExitWithdrawal(forged, approvalProof);
        vault.registerExitWithdrawal(unpaid, approvalProof);
        assertTrue(vault.usedNonces(alice, 2));
        vm.expectRevert(Vault.WithdrawalAlreadyPaid.selector);
        vault.registerExitWithdrawal(unpaid, approvalProof);

        bytes32[] memory queueProof = _siblings(keccak256(abi.encodePacked(uint8(33), uint64(9))));
        vault.registerExitQueued(queued, queueProof);
        vm.expectRevert(Vault.AlreadyRegistered.selector);
        vault.registerExitQueued(queued, queueProof);
        assertEq(vault.exitClaims(alice), 100e6);
        vm.warp(block.timestamp + WINDOW);
        assertEq(vault.claimExit(alice), 100e6);
    }

    function testAnApprovalTheVaultAlreadyPaidCannotRegister() public {
        _deposit(funder, alice, 100e6);
        ExitVerifier.ExitTerms memory terms = _addTerms(1, 0, 0, 0, 0, 100e6 * UNIT, new uint64[](0));
        ExitVerifier.Approval memory approval = _addApproval(alice, 40e6, 1);
        _post();
        uint64 issued = uint64(block.timestamp);
        Vault.Withdrawal memory signed = Vault.Withdrawal(alice, 40e6, 1, 1, 1, issued, issued + 86400);
        bytes32[] memory proof = _siblings(keccak256(abi.encodePacked(uint8(32), alice, uint64(1))));
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(KEY, vault.withdrawalDigest(signed));
        vault.withdraw(signed, seq, proof, abi.encodePacked(r, s, v), "");
        _startExit(terms);
        vm.expectRevert(Vault.WithdrawalAlreadyPaid.selector);
        vault.registerExitWithdrawal(approval, proof);
    }

    function testAShortfallPaysEveryClientTheSameFractionAndStakersOnlyWhatClientsLeave() public {
        // The vault holds 150 against client claims of 100 and 200 and a distribution of 30.
        _deposit(funder, alice, 150e6);
        ExitVerifier.ExitTerms memory terms = _addTerms(1, 0, 0, 0, 0, 150e6 * UNIT, new uint64[](0));
        ExitVerifier.AccountState memory a = _addAccount(alice, 100e6 * UNIT);
        ExitVerifier.AccountState memory b = _addAccount(bob, 200e6 * UNIT);
        _addDistribution(alice, 30e6);
        _post();
        _startExit(terms);
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        vault.registerExit(alice, _withAccountProof(alice, a), positions, markets);
        vault.registerExit(bob, _withAccountProof(bob, b), positions, markets);
        vault.registerExitDistribution(alice, 30e6, _siblings(keccak256(abi.encodePacked(uint8(13), alice))));
        vm.warp(block.timestamp + WINDOW);
        assertEq(vault.claimExit(alice), 50e6);
        assertEq(vault.claimExit(bob), 100e6);
        assertEq(vault.exitClientPool(), 150e6);
        assertEq(vault.exitDistributionPool(), 0);
        assertEq(vault.houseRemainder(), 0);
    }

    function testASolventExitPaysClaimsInFullThenDistributionsThenReleasesTheRestThroughTheTimelock() public {
        _deposit(funder, alice, 500e6);
        ExitVerifier.ExitTerms memory terms = _addTerms(1, 0, 0, 0, 0, 500e6 * UNIT, new uint64[](0));
        ExitVerifier.AccountState memory a = _addAccount(alice, 100e6 * UNIT);
        _addDistribution(bob, 80e6);
        _post();
        _startExit(terms);
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        vault.registerExit(alice, _withAccountProof(alice, a), positions, markets);
        vault.registerExitDistribution(bob, 80e6, _siblings(keccak256(abi.encodePacked(uint8(13), bob))));
        vm.warp(block.timestamp + WINDOW);

        vm.expectRevert(Vault.UnauthorizedGovernance.selector);
        vault.releaseHouseRemainder(funder);
        address treasury = makeAddr("treasury");
        _govern(address(vault), abi.encodeCall(Vault.releaseHouseRemainder, (treasury)));
        assertEq(usdc.balanceOf(treasury), 320e6);
        assertEq(vault.claimExit(alice), 100e6);
        assertEq(vault.claimExit(bob), 80e6);
        assertEq(usdc.balanceOf(address(vault)), 0);
    }

    function testNeitherThePauseNorASignerRotationStopsTheExit() public {
        _deposit(funder, alice, 100e6);
        ExitVerifier.ExitTerms memory terms = _addTerms(1, 0, 0, 0, 0, 100e6 * UNIT, new uint64[](0));
        ExitVerifier.AccountState memory a = _addAccount(alice, 100e6 * UNIT);
        _post();
        _govern(address(vault), abi.encodeCall(Vault.setPauses, (true, true)));
        _govern(address(vault), abi.encodeCall(Vault.setSigner, (makeAddr("new signer"), TEST_PQ_KEY)));
        _startExit(terms);
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        vault.registerExit(alice, _withAccountProof(alice, a), positions, markets);
        vm.warp(block.timestamp + WINDOW);
        assertEq(vault.claimExit(alice), 100e6);
    }

    function testDepositsAfterTheCursorAreRefundedToTheirPayerOnceAndSurplusesNever() public {
        _deposit(funder, alice, 100e6);
        ExitVerifier.ExitTerms memory terms = _addTerms(1, 0, 0, 0, 0, 100e6 * UNIT, new uint64[](0));
        _post();
        uint256 late = _deposit(funder, bob, 30e6);
        usdc.mint(address(vault), 10e6);
        uint256 surplus = vault.bookSurplus();
        _startExit(terms);
        assertEq(vault.exitRefundReserve(), 30e6);
        vm.expectRevert(abi.encodeWithSelector(Vault.NotRefundable.selector, 0));
        vault.refundDeposit(0);
        vm.expectRevert(abi.encodeWithSelector(Vault.NotRefundable.selector, surplus));
        vault.refundDeposit(surplus);
        vault.refundDeposit(late);
        assertEq(usdc.balanceOf(funder), 30e6, "the payer, not the beneficiary, is refunded");
        vm.expectRevert(abi.encodeWithSelector(Vault.NotRefundable.selector, late));
        vault.refundDeposit(late);
        assertEq(vault.exitRefundReserve(), 0);
    }

    function testADepositIdTheRootHoldsPastAGapIsNeverRefundedAndTheGapIs() public {
        // A reorganisation moved alice's credited deposit to id 1, behind bob's id 0, which the root
        // does not hold yet; a pending deposit at id 2 is past the gap too.
        uint256 gap = _deposit(funder, bob, 40e6);
        uint256 moved = _deposit(alice, alice, 100e6);
        uint256 pendingId = _deposit(funder, bob, 20e6);
        uint64[] memory gaps = new uint64[](1);
        gaps[0] = uint64(gap);
        ExitVerifier.ExitTerms memory terms = _addTerms(3, 0, 20e6 * UNIT, 0, 0, 120e6 * UNIT, gaps);
        ExitVerifier.AccountState memory a = _addAccount(alice, 100e6 * UNIT);
        bytes memory chainRef = bytes("pending past the gap");
        ExitVerifier.ReceiptLeaf memory pending = _addPending(chainRef, uint64(pendingId), bob, funder, 20e6 * UNIT);
        _post();
        _startExit(terms);
        assertTrue(
            vault.exitRefundableGap(gap) && !vault.exitRefundableGap(moved) && !vault.exitRefundableGap(pendingId)
        );
        assertEq(vault.exitRefundReserve(), 60e6, "the gap and the pending deposit, once each");
        vm.expectRevert(abi.encodeWithSelector(Vault.NotRefundable.selector, moved));
        vault.refundDeposit(moved);
        vm.expectRevert(abi.encodeWithSelector(Vault.NotRefundable.selector, pendingId));
        vault.refundDeposit(pendingId);
        vault.refundDeposit(gap);
        vault.refundReceipt(_proven(pending, PENDING), PENDING);
        assertEq(usdc.balanceOf(funder), 60e6);
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        vault.registerExit(alice, _withAccountProof(alice, a), positions, markets);
        vm.warp(block.timestamp + WINDOW);
        assertEq(vault.claimExit(alice), 100e6, "the moved deposit is paid once, as the balance it is");
        assertEq(usdc.balanceOf(address(vault)), 0);
    }

    function testAReversedDepositAtIdZeroWithAnEmptyRootIsReservedOnceThroughTheCursorRule() public {
        // The engine reversed the vault's only deposit before any root held a receipt: the terms
        // carry an empty cursor and no unheld, so the cursor rule alone refunds id 0 — were the
        // principal also unheld, the exit would reserve it twice.
        uint256 sole = _deposit(funder, alice, 40e6);
        assertEq(sole, 0);
        ExitVerifier.ExitTerms memory terms = _addTerms(0, 0, 0, 0, 0, 0, new uint64[](0));
        _post();
        _startExit(terms);
        assertEq(vault.exitRefundReserve(), 40e6, "the cursor rule's refund, reserved once");
        vault.refundDeposit(sole);
        assertEq(usdc.balanceOf(funder), 40e6, "the payer, not the beneficiary, is refunded");
        assertEq(vault.exitRefundReserve(), 0);
    }

    function testAProvenTermsWithMoreGapsThanTheBoundIsRefused() public {
        _deposit(funder, alice, 100e6);
        _addAccount(alice, 100e6 * UNIT);
        _post();
        uint64[] memory gaps = new uint64[](65);
        for (uint256 i; i < 65; ++i) {
            gaps[i] = uint64(i);
        }
        _addTerms(65, 0, 0, 0, 0, 0, gaps);
        vm.warp(block.timestamp + PERIOD);
        vm.expectRevert(abi.encodeWithSelector(Vault.InvalidExitProof.selector));
        vault.startExit(
            ExitVerifier.ExitTerms(65, 0, 0, 0, 0, 0, gaps), _siblings(keccak256(abi.encodePacked(uint8(24))))
        );
    }

    function _refuseMalformedGaps(uint64[] memory gaps) internal {
        _deposit(funder, alice, 100e6);
        _deposit(funder, alice, 100e6);
        _deposit(funder, alice, 100e6);
        _addTerms(3, 0, 0, 0, 0, 0, gaps);
        _post();
        vm.warp(block.timestamp + PERIOD);
        vm.expectRevert(abi.encodeWithSelector(Vault.InvalidExitProof.selector));
        vault.startExit(
            ExitVerifier.ExitTerms(3, 0, 0, 0, 0, 0, gaps), _siblings(keccak256(abi.encodePacked(uint8(24))))
        );
    }

    function testAProvenTermsWithAnUnsortedGapListIsRefused() public {
        uint64[] memory gaps = new uint64[](2);
        (gaps[0], gaps[1]) = (2, 1);
        _refuseMalformedGaps(gaps);
    }

    function testAProvenTermsWithADuplicateGapIsRefused() public {
        uint64[] memory gaps = new uint64[](2);
        (gaps[0], gaps[1]) = (1, 1);
        _refuseMalformedGaps(gaps);
    }

    function testAGapAtTheCursorIsRefundedAndReservedOnceThroughTheCursorRule() public {
        for (uint256 i; i < 3; ++i) {
            _deposit(funder, alice, 100e6);
        }
        uint256 past = _deposit(funder, bob, 50e6);
        uint64[] memory gaps = new uint64[](1);
        gaps[0] = uint64(past);
        ExitVerifier.ExitTerms memory terms = _addTerms(3, 0, 0, 0, 0, 300e6 * UNIT, gaps);
        ExitVerifier.AccountState memory a = _addAccount(alice, 300e6 * UNIT);
        _post();
        _startExit(terms);
        assertFalse(vault.exitRefundableGap(past), "the cursor rule refunds it, not the gap");
        assertEq(vault.exitRefundReserve(), 50e6, "reserved once");
        vault.refundDeposit(past);
        assertEq(usdc.balanceOf(funder), 50e6);
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        vault.registerExit(alice, _withAccountProof(alice, a), positions, markets);
        vm.warp(block.timestamp + WINDOW);
        assertEq(vault.claimExit(alice), 300e6);
        assertEq(usdc.balanceOf(address(vault)), 0);
    }

    function testTheExitStartsAgainstARootWhoseGapIsPastTheVaultsDepositCount() public {
        // A reorganisation orphaned the engine's credits at ids 6 and 7, and the vault kept six
        // deposits. The root was taken between the two reversals: cursor 8, the gap 6, and id 7's
        // receipt still live. The cursor clamps to the vault's six, past which nothing is refunded.
        for (uint256 i; i < 6; ++i) {
            _deposit(funder, alice, 100e6);
        }
        uint64[] memory gaps = new uint64[](1);
        gaps[0] = 6;
        ExitVerifier.ExitTerms memory terms = _addTerms(8, 6, 0, 0, 0, 100e6 * UNIT, gaps);
        _addAccount(alice, 600e6 * UNIT);
        _post();
        _startExit(terms);
        assertGt(vault.exitStartedAt(), 0, "the exit started");
        assertEq(vault.exitDepositCursor(), 6);
        assertFalse(vault.exitRefundableGap(6));
        assertEq(vault.exitRefundReserve(), 0, "no deposit from the clamped cursor on, and none named");
    }

    function testAGapBelowAClampedCursorIsRefundedWhileOnePastItIsSkipped() public {
        // The root names gaps 5 and 7 below its cursor 9, with live receipts at 6 and 8 (the
        // house's); the vault holds ids 0 to 6, bob's deposit at 5 among them.
        for (uint256 i; i < 5; ++i) {
            _deposit(funder, alice, 100e6);
        }
        uint256 gap = _deposit(bob, bob, 40e6);
        uint256 held = _deposit(funder, alice, 100e6);
        uint64[] memory gaps = new uint64[](2);
        (gaps[0], gaps[1]) = (uint64(gap), 7);
        ExitVerifier.ExitTerms memory terms = _addTerms(9, 5, 0, 0, 0, 200e6 * UNIT, gaps);
        ExitVerifier.AccountState memory a = _addAccount(alice, 600e6 * UNIT);
        _post();
        _startExit(terms);
        assertEq(vault.exitDepositCursor(), 7);
        assertTrue(vault.exitRefundableGap(gap) && !vault.exitRefundableGap(7));
        assertEq(vault.exitRefundReserve(), 40e6, "the gap below the cursor, at the vault's own amount");
        vm.expectRevert(abi.encodeWithSelector(Vault.NotRefundable.selector, held));
        vault.refundDeposit(held);
        vm.expectRevert(abi.encodeWithSelector(Vault.NotRefundable.selector, 7));
        vault.refundDeposit(7);
        vault.refundDeposit(gap);
        assertEq(usdc.balanceOf(bob), 40e6);
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        vault.registerExit(alice, _withAccountProof(alice, a), positions, markets);
        vm.warp(block.timestamp + WINDOW);
        assertEq(vault.claimExit(alice), 600e6);
        assertEq(usdc.balanceOf(address(vault)), 0);
    }

    function testUnheldPrincipalPastTheNamedGapsStaysInTheVault() public {
        // The root names one gap and commits more unheld principal than it holds: the gap refunds by
        // id out of the reserve, and the unnamed principal stays reserved, never entering the pools.
        uint256 gap = _deposit(funder, bob, 40e6);
        _deposit(alice, alice, 100e6);
        uint64[] memory gaps = new uint64[](1);
        gaps[0] = uint64(gap);
        ExitVerifier.ExitTerms memory terms = _addTerms(2, 0, 0, 0, 30e6 * UNIT, 100e6 * UNIT, gaps);
        ExitVerifier.AccountState memory a = _addAccount(alice, 100e6 * UNIT);
        _post();
        _startExit(terms);
        assertEq(vault.exitRefundReserve(), 70e6);
        vault.refundDeposit(gap);
        assertEq(vault.exitRefundReserve(), 30e6, "the unnamed principal stays reserved");
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        vault.registerExit(alice, _withAccountProof(alice, a), positions, markets);
        vm.warp(block.timestamp + WINDOW);
        assertEq(vault.claimExit(alice), 70e6, "the claim pays from what the unnamed principal left");
        vm.prank(address(governance));
        vm.expectRevert(abi.encodeWithSelector(Vault.NoHouseRemainder.selector));
        vault.releaseHouseRemainder(makeAddr("treasury"));
        assertEq(usdc.balanceOf(address(vault)), 30e6, "the unnamed principal is never paid out");
    }

    function testAClaimAtAnOlderRootIsDeductedAndTheExitProvesOnlyItsOwnRoot() public {
        usdc.mint(address(vault), 200e6);
        bytes32 key = keccak256(abi.encodePacked(uint8(13), bob));
        _addTerms(0, 0, 0);
        _addDistribution(bob, 30e6);
        _post();
        uint64 older = seq;
        bytes32[] memory olderSiblings = _siblings(key);
        delete keys;
        delete values;
        ExitVerifier.ExitTerms memory terms = _addTerms(0, 0, 0);
        _addDistribution(bob, 50e6);
        _post();

        assertEq(vault.claimDistribution(bob, 30e6, older, olderSiblings), 30e6);
        _startExit(terms);

        bytes32[] memory exitSiblings = _siblings(key);
        vm.expectRevert(Vault.ExitActive.selector);
        vault.claimDistribution(bob, 30e6, older, olderSiblings);
        vm.expectRevert(Vault.ExitActive.selector);
        vault.claimDistribution(bob, 50e6, seq, exitSiblings);
        vm.expectRevert(Vault.InvalidEntitlementProof.selector);
        vault.registerExitDistribution(bob, 30e6, olderSiblings);
        vault.registerExitDistribution(bob, 50e6, exitSiblings);
        assertEq(vault.exitDistributionClaims(bob), 20e6);
        assertEq(vault.distributionsPaid(), 30e6);
    }

    function testEmissionsStayClaimableAfterTheExitAtAnyRootOfTheSigner() public {
        _followWithMinter();
        bytes32 key = keccak256(abi.encodePacked(uint8(8), bob));
        _addTerms(0, 0, 0);
        _leaf(key, keccak256(abi.encode(uint256(3e18))));
        _post();
        uint64 older = seq;
        bytes32[] memory olderSiblings = _siblings(key);
        delete keys;
        delete values;
        ExitVerifier.ExitTerms memory terms = _addTerms(0, 0, 0);
        _leaf(key, keccak256(abi.encode(uint256(5e18))));
        _post();
        _startExit(terms);

        assertEq(minter.claimEmissions(bob, 3e18, older, olderSiblings), 3e18);
        assertEq(minter.claimEmissions(bob, 5e18, seq, _siblings(key)), 2e18);
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.NothingToClaim.selector, 3e18, 5e18));
        minter.claimEmissions(bob, 3e18, older, olderSiblings);
        assertEq(minter.monkey().balanceOf(bob), 5e18);
    }

    function testAChangeOfSignerBeforeTheExitEndsEmissionClaimsOnItsRootButNotTheExit() public {
        ExitVerifier.ExitTerms memory terms = _rootWithEmissionAndDistribution();
        _govern(address(vault), abi.encodeCall(Vault.setSigner, (makeAddr("next signer"), TEST_PQ_KEY)));
        _startExit(terms);
        _assertEmissionRefusedAndDistributionRegisters(Vault.InvalidSignerEpoch.selector);
    }

    function testARetirementBeforeTheExitEndsEmissionClaimsOnItsRootButNotTheExit() public {
        ExitVerifier.ExitTerms memory terms = _rootWithEmissionAndDistribution();
        vm.prank(multisig);
        vault.retireSigner();
        _startExit(terms);
        _assertEmissionRefusedAndDistributionRegisters(Vault.NoSigner.selector);
    }

    function testAChangeOfSignerAfterTheExitEndsEmissionClaimsOnItsRootButNotTheExit() public {
        _startExit(_rootWithEmissionAndDistribution());
        _govern(address(vault), abi.encodeCall(Vault.setSigner, (makeAddr("next signer"), TEST_PQ_KEY)));
        _assertEmissionRefusedAndDistributionRegisters(Vault.InvalidSignerEpoch.selector);
    }

    function testARetirementAfterTheExitEndsEmissionClaimsOnItsRootButNotTheExit() public {
        _startExit(_rootWithEmissionAndDistribution());
        vm.prank(multisig);
        vault.retireSigner();
        _assertEmissionRefusedAndDistributionRegisters(Vault.NoSigner.selector);
    }

    /// @dev Posts a root holding bob's entitlement of 3 MONKEY and distribution of 30 USDC, for a
    /// minter that follows the vault.
    function _rootWithEmissionAndDistribution() private returns (ExitVerifier.ExitTerms memory terms) {
        _followWithMinter();
        usdc.mint(address(vault), 100e6);
        terms = _addTerms(0, 0, 0);
        _leaf(keccak256(abi.encodePacked(uint8(8), bob)), keccak256(abi.encode(uint256(3e18))));
        _addDistribution(bob, 30e6);
        _post();
    }

    /// @dev No checkpoint can follow the exit, so the entitlement stays unminted, while the exit
    /// still registers the distribution against the same root.
    function _assertEmissionRefusedAndDistributionRegisters(bytes4 refusal) private {
        bytes32[] memory emission = _siblings(keccak256(abi.encodePacked(uint8(8), bob)));
        vm.expectRevert(refusal);
        minter.claimEmissions(bob, 3e18, seq, emission);
        vault.registerExitDistribution(bob, 30e6, _siblings(keccak256(abi.encodePacked(uint8(13), bob))));
        assertEq(vault.exitDistributionClaims(bob), 30e6);
    }

    /// @dev Deploys a minter and has the timelock name this vault for it, before any checkpoint, so the
    /// timelock's delay moves no exit timing.
    function _followWithMinter() private {
        minter = new MonkeyMinter(governance, 1e18, EMISSIONS_START);
        _govern(address(minter), abi.encodeCall(MonkeyMinter.setVault, (vault)));
    }

    function testADistributionPaidBeforeTheExitIsDeductedFromItsClaim() public {
        // Bob is paid 30 of a 50 distribution while the engine runs; carol all of her 30.
        usdc.mint(address(vault), 200e6);
        _addTerms(0, 0, 0);
        _addDistribution(bob, 30e6);
        _addDistribution(carol, 30e6);
        _post();
        vault.claimDistribution(bob, 30e6, seq, _siblings(keccak256(abi.encodePacked(uint8(13), bob))));
        vault.claimDistribution(carol, 30e6, seq, _siblings(keccak256(abi.encodePacked(uint8(13), carol))));
        delete keys;
        delete values;
        ExitVerifier.ExitTerms memory terms = _addTerms(0, 0, 0);
        _addDistribution(bob, 50e6);
        _addDistribution(carol, 30e6);
        _post();
        _startExit(terms);
        vault.registerExitDistribution(bob, 50e6, _siblings(keccak256(abi.encodePacked(uint8(13), bob))));
        vault.registerExitDistribution(carol, 30e6, _siblings(keccak256(abi.encodePacked(uint8(13), carol))));
        assertEq(vault.exitDistributionClaims(bob), 20e6);
        assertEq(vault.exitDistributionClaims(carol), 0);
        assertEq(vault.totalExitDistributionClaims(), 20e6);
        vm.warp(block.timestamp + WINDOW);
        assertEq(vault.claimExit(bob), 20e6);
        vm.expectRevert(Vault.NoExitClaim.selector);
        vault.claimExit(carol);
        assertEq(usdc.balanceOf(bob), 50e6);
        assertEq(usdc.balanceOf(carol), 30e6);
    }

    function testWithNoCheckpointEveryDepositIsRefundedAndNothingRegisters() public {
        uint256 first = _deposit(funder, alice, 50e6);
        uint256 second = _deposit(alice, alice, 20e6);
        vm.warp(block.timestamp + PERIOD);
        vault.startExit(ExitVerifier.ExitTerms(9, 0, 9, 9, 9, 9, new uint64[](0)), new bytes32[](0));
        assertEq(vault.exitDepositCursor(), 0);
        assertEq(vault.exitRefundReserve(), 70e6);
        assertEq(vault.exitHeldReserve(), 0);
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        ExitVerifier.AccountState memory state;
        vm.expectRevert(Vault.NoCheckpoint.selector);
        vault.registerExit(alice, state, positions, markets);
        vault.refundDeposit(first);
        vault.refundDeposit(second);
        assertEq(usdc.balanceOf(funder), 50e6);
        assertEq(usdc.balanceOf(alice), 20e6);
    }

    function testAPendingDepositIsRefundedOnlyAsTheRootAndTheVaultRecordBothHoldIt() public {
        _deposit(funder, alice, 100e6);
        uint256 pendingId = _deposit(funder, bob, 40e6);
        ExitVerifier.ExitTerms memory terms = _addTerms(2, 0, 40e6 * UNIT, 0, 0, 140e6 * UNIT, new uint64[](0));
        bytes memory chainRef = bytes("00000000000000000101:0xblock:0xtx:3");
        ExitVerifier.ReceiptLeaf memory pending = _addPending(chainRef, uint64(pendingId), bob, funder, 40e6 * UNIT);
        _post();
        _startExit(terms);
        assertEq(vault.exitRefundReserve(), 40e6);
        pending = _proven(pending, PENDING);
        ExitVerifier.ReceiptLeaf memory other = ExitVerifier.ReceiptLeaf(
            pending.chainRef, pending.depositId, pending.account, bob, pending.amount, pending.siblings
        );
        vm.expectRevert(Vault.InvalidExitProof.selector);
        vault.refundReceipt(other, PENDING);
        vm.expectRevert(Vault.InvalidExitProof.selector);
        vault.refundReceipt(pending, CREDIT);
        vm.expectRevert(abi.encodeWithSelector(Vault.NotRefundable.selector, pendingId));
        vault.refundDeposit(pendingId);
        vault.refundReceipt(pending, PENDING);
        assertEq(usdc.balanceOf(funder), 40e6);
        vm.expectRevert(abi.encodeWithSelector(Vault.NotRefundable.selector, pendingId));
        vault.refundReceipt(pending, PENDING);
    }

    function testAPendingLeafWhoseAmountOrPayerDiffersFromTheVaultsRecordRefundsTheVaultsDepositToItsPayerOnce()
        public
    {
        // The root holds a pending receipt at id 0 the vault's record does not match, so no claim pays
        // the vault's own deposit there: it goes back to its payer, once, beside the pending reserve.
        _deposit(funder, alice, 100e6);
        ExitVerifier.ExitTerms memory terms = _addTerms(1, 0, 141e6 * UNIT, 0, 0, 141e6 * UNIT, new uint64[](0));
        ExitVerifier.ReceiptLeaf memory amount = _addPending(bytes("another amount"), 0, alice, funder, 41e6 * UNIT);
        ExitVerifier.ReceiptLeaf memory payer = _addPending(bytes("another payer"), 0, alice, bob, 100e6 * UNIT);
        _post();
        _startExit(terms);
        assertEq(vault.exitRefundReserve(), 141e6);
        vault.refundReceipt(_proven(amount, PENDING), PENDING);
        assertEq(usdc.balanceOf(funder), 100e6);
        assertEq(vault.exitRefundReserve(), 100e6, "the other receipt's pending reserve stays");
        vm.expectRevert(abi.encodeWithSelector(Vault.NotRefundable.selector, 0));
        vault.refundReceipt(_proven(payer, PENDING), PENDING);
        vm.warp(block.timestamp + WINDOW);
        vm.expectRevert(Vault.ClaimWindowClosed.selector);
        vault.refundReceipt(_proven(payer, PENDING), PENDING);
    }

    function testHeldPrincipalAndRefundsStayOutOfThePoolsAndTheRemainder() public {
        // 100 credited, 30 held, 20 pending, and 10 deposited after the root.
        _deposit(funder, alice, 100e6);
        _deposit(makeAddr("sanctioned"), alice, 30e6);
        uint256 pendingId = _deposit(funder, bob, 20e6);
        ExitVerifier.ExitTerms memory terms =
            _addTerms(3, 0, 20e6 * UNIT, 30e6 * UNIT, 0, 150e6 * UNIT, new uint64[](0));
        ExitVerifier.AccountState memory a = _addAccount(alice, 60e6 * UNIT);
        bytes memory chainRef = bytes("pending");
        ExitVerifier.ReceiptLeaf memory pending = _addPending(chainRef, uint64(pendingId), bob, funder, 20e6 * UNIT);
        _post();
        uint256 late = _deposit(bob, bob, 10e6);
        _startExit(terms);
        assertEq(vault.exitRefundReserve(), 30e6);
        assertEq(vault.exitHeldReserve(), 30e6);
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        vault.registerExit(alice, _withAccountProof(alice, a), positions, markets);
        vm.warp(block.timestamp + WINDOW);
        assertEq(vault.claimExit(alice), 60e6);
        assertEq(vault.houseRemainder(), 40e6);
        _govern(address(vault), abi.encodeCall(Vault.releaseHouseRemainder, (makeAddr("treasury"))));
        vault.refundDeposit(late);
        vault.refundReceipt(_proven(pending, PENDING), PENDING);
        assertEq(usdc.balanceOf(address(vault)), 30e6, "only the held principal stays");
    }

    function testRegistrationAndPaymentNeedTheExitToHaveStarted() public {
        _addTerms(0, 0, 0);
        _post();
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        ExitVerifier.AccountState memory state;
        vm.expectRevert(Vault.ExitNotStarted.selector);
        vault.registerExit(alice, state, positions, markets);
        vm.expectRevert(Vault.ExitNotStarted.selector);
        vault.claimExit(alice);
        vm.expectRevert(Vault.ExitNotStarted.selector);
        vault.refundDeposit(0);
        TimelockController timelock = governance;
        vm.prank(address(timelock));
        vm.expectRevert(Vault.ExitNotStarted.selector);
        vault.releaseHouseRemainder(alice);
    }

    /// @dev A USD market leaf marked at `mark`, with no client aggregates or state hash.
    function _usdMarketHash(int128 mark) private pure returns (bytes32) {
        return
            keccak256(abi.encode(true, mark, uint8(0), uint32(0), false, int128(0), int128(0), int128(0), bytes32(0)));
    }
}
