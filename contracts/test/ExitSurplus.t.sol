// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ExitVerifier} from "../src/ExitVerifier.sol";
import {Vault} from "../src/Vault.sol";
import {ExitTest} from "./helpers/ExitTest.sol";

/// The exit's attribution counts booked surpluses, as the root's held receipts do: a surplus the root holds leaves
/// every unnamed deposit's principal reserved, one at a named gap is neither refunded nor kept, and one at an
/// unnamed gap is kept with the rest.
contract ExitSurplusTest is ExitTest {
    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");
    int128 internal constant TEN = 10e6 * UNIT;

    /// Alice's 100 at id 0, which the root credits, then `count` deposits of 10 from bob.
    function _deposits(uint256 count) internal {
        _deposit(alice, alice, 100e6);
        for (uint256 i; i < count; ++i) {
            _deposit(bob, bob, 10e6);
        }
    }

    /// The ids from `first` on, `count` of them.
    function _ids(uint64 first, uint64 count) internal pure returns (uint64[] memory ids) {
        ids = new uint64[](count);
        for (uint64 i; i < count; ++i) {
            ids[i] = first + i;
        }
    }

    /// Bob's 65 deposits at ids 1 to 65 are missing from the root: it names the lowest 64, and the engine never
    /// recorded id 65, so `unheld` is zero. The root holds the surplus booked at id 66 as a held receipt.
    function testABookedSurplusTheRootHoldsLeavesTheUnnamedPrincipalReserved() public {
        _deposits(65);
        usdc.mint(address(vault), 10e6);
        uint256 surplus = vault.bookSurplus();
        _addHeld(bytes("surplus"), uint64(surplus), address(0), address(0), TEN);
        ExitVerifier.ExitTerms memory terms = _addTerms(67, 0, 0, TEN, 0, 100e6 * UNIT + TEN, _ids(1, 64));
        ExitVerifier.AccountState memory a = _addAccount(alice, 200e6 * UNIT);
        _post();
        _startExit(terms);
        assertEq(vault.exitRefundReserve(), 650e6, "the named gaps and the unnamed id 65");
        assertEq(vault.exitHeldReserve(), 10e6);
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        vault.registerExit(alice, _withAccountProof(alice, a), positions, markets);
        vm.warp(block.timestamp + WINDOW);
        assertEq(vault.claimExit(alice), 100e6, "the unnamed principal stays out of the client pool");
    }

    /// A surplus at an id the root names as a gap is attributed there: it is not refunded, and it is not kept, so
    /// it reaches the pools.
    function testASurplusAtANamedGapIsNeitherRefundedNorKept() public {
        _deposits(0);
        usdc.mint(address(vault), 10e6);
        uint256 surplus = vault.bookSurplus();
        _deposit(bob, bob, 30e6);
        ExitVerifier.ExitTerms memory terms = _addTerms(3, 0, 0, 0, 0, 130e6 * UNIT, _ids(uint64(surplus), 1));
        ExitVerifier.AccountState memory a = _addAccount(alice, 200e6 * UNIT);
        _post();
        _startExit(terms);
        assertEq(vault.exitRefundReserve(), 0);
        vm.expectRevert(abi.encodeWithSelector(Vault.NotRefundable.selector, surplus));
        vault.refundDeposit(surplus);
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        vault.registerExit(alice, _withAccountProof(alice, a), positions, markets);
        vm.warp(block.timestamp + WINDOW);
        assertEq(vault.claimExit(alice), 140e6);
    }

    /// The root holds bob's stale receipt of 25 at the id a surplus of 10 took. Naming the id moves the attribution
    /// by the surplus's whole principal, so the reserve keeps only the unnamed id 66's 10.
    function testAnUnmatchedReceiptAtASurplusIdMovesTheAttributionByTheSurplus() public {
        _deposit(alice, alice, 100e6);
        usdc.mint(address(vault), 10e6);
        uint256 surplus = vault.bookSurplus();
        for (uint256 i; i < 65; ++i) {
            _deposit(bob, bob, 10e6);
        }
        ExitVerifier.ReceiptLeaf memory stale = _addHeld(bytes("stale"), uint64(surplus), bob, bob, 25e6 * UNIT);
        ExitVerifier.ExitTerms memory terms = _addTerms(67, 0, 0, 25e6 * UNIT, 0, 125e6 * UNIT, _ids(2, 64));
        _post();
        _startExit(terms);
        assertEq(vault.exitRefundReserve(), 640e6, "the receipt over-attributes id 1 by 15 until it is named");
        vault.refundReceipt(_proven(stale, HELD), HELD);
        assertEq(vault.exitRefundReserve(), 650e6, "the named gaps and the unnamed id 66");
        assertEq(vault.exitHeldReserve(), 0);
        assertTrue(vault.depositRefunded(surplus));
    }

    /// The root names ids 1 to 64 and leaves the surplus booked at id 65 unnamed, which the engine never recorded:
    /// the exit keeps it, as it keeps every unnamed id's principal.
    function testASurplusAtAnUnnamedGapIsKept() public {
        _deposits(64);
        usdc.mint(address(vault), 10e6);
        assertEq(vault.bookSurplus(), 65);
        _deposit(bob, bob, 10e6);
        ExitVerifier.ExitTerms memory terms = _addTerms(67, 0, 0, 0, 0, 110e6 * UNIT, _ids(1, 64));
        _post();
        _startExit(terms);
        assertEq(vault.exitRefundReserve(), 650e6, "the named gaps and the unnamed surplus");
    }

    /// A surplus below the finalised frontier's deposit count has settled: the span the exit attributes starts
    /// past it, so nothing is reserved for it.
    function testASurplusBelowTheDepositBaseIsOutsideTheAttributedSpan() public {
        usdc.mint(address(vault), 10e6);
        assertEq(vault.bookSurplus(), 0);
        _deposit(alice, alice, 100e6);
        ExitVerifier.ExitTerms memory terms = _addTerms(2, 1, 0, 0, 0, 100e6 * UNIT, new uint64[](0));
        ExitVerifier.AccountState memory a = _addAccount(alice, 200e6 * UNIT);
        _post();
        _startExit(terms);
        assertEq(vault.exitRefundReserve(), 0);
        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        vault.registerExit(alice, _withAccountProof(alice, a), positions, markets);
        vm.warp(block.timestamp + WINDOW);
        assertEq(vault.claimExit(alice), 110e6);
    }

    /// With no checkpoint posted the terms are ignored, whatever deposit base they name.
    function testWithNoCheckpointTheTermsDepositBaseIsIgnored() public {
        usdc.mint(address(vault), 10e6);
        vault.bookSurplus();
        uint256 paid = _deposit(alice, alice, 20e6);
        vm.warp(block.timestamp + PERIOD);
        vault.startExit(ExitVerifier.ExitTerms(9, 1, 9, 9, 9, 9, new uint64[](0)), new bytes32[](0));
        assertEq(vault.exitRefundReserve(), 20e6);
        vault.refundDeposit(paid);
        assertEq(usdc.balanceOf(alice), 20e6);
    }
}
