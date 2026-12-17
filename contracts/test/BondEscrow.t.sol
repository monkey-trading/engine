// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";

import {BondEscrow} from "../src/BondEscrow.sol";
import {IDisputeContracts, Staking} from "../src/Staking.sol";
import {FeeOnTransferToken} from "./mocks/FeeOnTransferToken.sol";
import {TestBondDispute} from "./mocks/TestBondDispute.sol";
import {BondEscrowTest} from "./helpers/BondEscrowTest.sol";

/// Who may post and settle bonds, what each outcome returns and forfeits, how forfeits are paid and claimed, and
/// how each kind's multiplier doubles and halves back.
contract BondEscrowUnitTest is BondEscrowTest {
    address internal challenger = makeAddr("challenger");
    address internal publisher = makeAddr("publisher");
    address internal operator = makeAddr("operator");

    function setUp() public {
        _deployEscrow();
    }

    /// Each refusal is an external call, so every one runs.
    function test_TheConstructorRefusesAMissingTokenOrVaultAndInvalidValues() public {
        vm.expectRevert(BondEscrow.ZeroAddress.selector);
        this.deploy(IERC20(makeAddr("no code")), address(standIn), 1, 1, 1, 1);
        vm.expectRevert(BondEscrow.ZeroAddress.selector);
        this.deploy(usdc, address(0), 1, 1, 1, 1);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InvalidBond.selector, BondEscrow.Kind.Availability, 0));
        this.deploy(usdc, address(standIn), 0, 1, 1, 1);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InvalidBond.selector, BondEscrow.Kind.Price, 0));
        this.deploy(usdc, address(standIn), 1, 0, 1, 1);
        uint256 tooLarge = (type(uint256).max >> 64) + 1;
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InvalidBond.selector, BondEscrow.Kind.Replay, tooLarge));
        this.deploy(usdc, address(standIn), 1, 1, tooLarge, 1);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InvalidForfeit.selector, 0));
        this.deploy(usdc, address(standIn), 1, 1, 1, 0);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InvalidForfeit.selector, 10_001));
        this.deploy(usdc, address(standIn), 1, 1, 1, 10_001);

        BondEscrow largest = this.deploy(usdc, address(standIn), type(uint256).max >> 64, 1, 1, 10_000);
        assertEq(largest.baseBond(BondEscrow.Kind.Availability), type(uint256).max >> 64);
    }

    function deploy(
        IERC20 token,
        address vault,
        uint256 availabilityBond,
        uint256 priceBond,
        uint256 replayBond,
        uint256 forfeitBps
    ) external returns (BondEscrow) {
        return new BondEscrow(token, vault, availabilityBond, priceBond, replayBond, forfeitBps);
    }

    function test_EachKindsBondStartsAtItsBase() public view {
        assertEq(escrow.bondOf(BondEscrow.Kind.Availability), 5_000e6);
        assertEq(escrow.bondOf(BondEscrow.Kind.Price), 25_000e6);
        assertEq(escrow.bondOf(BondEscrow.Kind.Replay), 25_000e6);
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Price), 1);
        assertEq(escrow.vault(), address(standIn));
        assertEq(address(escrow.usdc()), address(usdc));
        assertEq(escrow.inconclusiveForfeitBps(), 2_000);
    }

    function test_OnlyTheVaultsDisputeContractsPost() public {
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NotDisputeContract.selector, address(this)));
        escrow.post(BondEscrow.Kind.Price, challenger);
        TestBondDispute unnamed = new TestBondDispute(Staking(address(0)), escrow);
        usdc.mint(challenger, PRICE_BOND);
        vm.startPrank(challenger);
        usdc.approve(address(unnamed), PRICE_BOND);
        usdc.approve(address(prices), PRICE_BOND);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NotDisputeContract.selector, address(unnamed)));
        unnamed.challenge(BondEscrow.Kind.Price);
        vm.stopPrank();

        // A vault that reverts, or answers anything but true, names no one.
        vm.mockCallRevert(
            address(standIn), abi.encodeCall(IDisputeContracts.isDisputeContract, (address(prices))), "down"
        );
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NotDisputeContract.selector, address(prices)));
        prices.challenge(BondEscrow.Kind.Price);
        vm.clearMockedCalls();
        vm.mockCall(
            address(standIn),
            abi.encodeCall(IDisputeContracts.isDisputeContract, (address(prices))),
            abi.encode(uint256(2))
        );
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NotDisputeContract.selector, address(prices)));
        prices.challenge(BondEscrow.Kind.Price);
        vm.clearMockedCalls();

        // An escrow deployed before its vault exists takes nothing until the vault does.
        BondEscrow early = new BondEscrow(usdc, makeAddr("planned vault"), 1, 1, 1, 1);
        TestBondDispute disputeOfEarly = new TestBondDispute(Staking(address(0)), early);
        usdc.mint(address(this), 1);
        usdc.approve(address(disputeOfEarly), 1);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NotDisputeContract.selector, address(disputeOfEarly)));
        disputeOfEarly.challenge(BondEscrow.Kind.Price);
        assertEq(usdc.balanceOf(address(escrow)), 0);
    }

    /// The vault's set is read at each post, so a dispute contract the timelock adds later posts as the first ones.
    function test_ADisputeContractTheVaultAddsLaterPosts() public {
        TestBondDispute later = new TestBondDispute(Staking(address(0)), escrow);
        address timelock = makeAddr("timelock");
        standIn.handNaming(timelock);
        vm.prank(timelock);
        standIn.name(address(later), true);
        (uint256 id, uint256 amount) = _challenge(later, challenger, BondEscrow.Kind.Replay);
        assertEq(amount, REPLAY_BOND);
        (address holder,,,,,) = escrow.bonds(id);
        assertEq(holder, address(later));
    }

    function test_APostTakesTheBondInForceFromThePayer() public {
        usdc.mint(challenger, PRICE_BOND);
        vm.startPrank(challenger);
        usdc.approve(address(prices), PRICE_BOND);
        vm.expectEmit(address(escrow));
        emit BondEscrow.BondPosted(1, address(prices), BondEscrow.Kind.Price, challenger, PRICE_BOND);
        (uint256 id, uint256 amount) = prices.challenge(BondEscrow.Kind.Price);
        vm.stopPrank();

        assertEq(id, 1);
        assertEq(amount, PRICE_BOND);
        assertEq(escrow.bondCount(), 1);
        (address holder, BondEscrow.Kind kind, BondEscrow.Status status, address payer, uint256 held, uint256 unpaid) =
            escrow.bonds(id);
        assertEq(holder, address(prices));
        assertEq(uint8(kind), uint8(BondEscrow.Kind.Price));
        assertEq(uint8(status), uint8(BondEscrow.Status.Open));
        assertEq(payer, challenger);
        assertEq(held, PRICE_BOND);
        assertEq(unpaid, 0);
        assertEq(usdc.balanceOf(challenger), 0);
        assertEq(usdc.balanceOf(address(escrow)), PRICE_BOND);

        // Without the bond's approval nothing posts.
        usdc.mint(challenger, PRICE_BOND - 1);
        vm.startPrank(challenger);
        usdc.approve(address(prices), PRICE_BOND - 1);
        vm.expectRevert();
        prices.challenge(BondEscrow.Kind.Price);
        vm.stopPrank();
    }

    function test_APostRefusesNoPayerOrTheEscrowItself() public {
        vm.startPrank(address(prices));
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InvalidPayer.selector, address(0)));
        escrow.post(BondEscrow.Kind.Price, address(0));
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InvalidPayer.selector, address(escrow)));
        escrow.post(BondEscrow.Kind.Price, address(escrow));
        vm.stopPrank();
    }

    /// A token that keeps a fee would leave the escrow holding less than it owes, so it is refused.
    function test_AFeeOnTransferTokenIsRefused() public {
        FeeOnTransferToken token = new FeeOnTransferToken();
        BondEscrow feeEscrow = new BondEscrow(IERC20(address(token)), address(standIn), 100e6, 100e6, 100e6, 2_000);
        TestBondDispute dispute = new TestBondDispute(Staking(address(0)), feeEscrow);
        standIn.name(address(dispute), true);
        token.mint(challenger, 100e6);
        // The dispute contract holds enough to send the whole bond, of which the escrow receives less.
        token.mint(address(dispute), 1e6);
        vm.startPrank(challenger);
        token.approve(address(dispute), 100e6);
        vm.expectRevert(BondEscrow.InexactTransfer.selector);
        dispute.challenge(BondEscrow.Kind.Price);
        vm.stopPrank();
    }

    function test_AWonChallengeReturnsItsBondAndRaisesNothing() public {
        (uint256 id,) = _challenge(prices, challenger, BondEscrow.Kind.Price);
        vm.expectEmit(address(escrow));
        emit BondEscrow.BondSettled(id, BondEscrow.Outcome.Won, PRICE_BOND, 0);
        assertEq(prices.settle(id, BondEscrow.Outcome.Won), 0);

        assertEq(escrow.claimable(challenger), PRICE_BOND);
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Price), 1);
        (,, BondEscrow.Status status,,, uint256 unpaid) = escrow.bonds(id);
        assertEq(uint8(status), uint8(BondEscrow.Status.Settled));
        assertEq(unpaid, 0);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InsufficientForfeit.selector, 0, 1));
        prices.pay(id, publisher, 1);

        assertEq(escrow.claim(challenger), PRICE_BOND);
        assertEq(usdc.balanceOf(challenger), PRICE_BOND);
        assertEq(usdc.balanceOf(address(escrow)), 0);
    }

    /// A lost availability challenge pays the publisher's gas and the rest to the dispute's other winner.
    function test_ALostChallengeForfeitsItsBondToTheWinners() public {
        (uint256 id,) = _challenge(availability, challenger, BondEscrow.Kind.Availability);
        vm.expectEmit(address(escrow));
        emit BondEscrow.BondSettled(id, BondEscrow.Outcome.Lost, 0, AVAILABILITY_BOND);
        vm.expectEmit(address(escrow));
        emit BondEscrow.MultiplierRaised(BondEscrow.Kind.Availability, 2, 2 * AVAILABILITY_BOND);
        assertEq(availability.settle(id, BondEscrow.Outcome.Lost), AVAILABILITY_BOND);
        assertEq(escrow.claimable(challenger), 0);

        vm.expectEmit(address(escrow));
        emit BondEscrow.BondPaid(id, publisher, 300e6);
        availability.pay(id, publisher, 300e6);
        availability.pay(id, operator, AVAILABILITY_BOND - 300e6);
        (,,,,, uint256 unpaid) = escrow.bonds(id);
        assertEq(unpaid, 0);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InsufficientForfeit.selector, 0, 1));
        availability.pay(id, operator, 1);

        vm.prank(makeAddr("anyone"));
        escrow.claim(publisher);
        escrow.claim(operator);
        assertEq(usdc.balanceOf(publisher), 300e6);
        assertEq(usdc.balanceOf(operator), AVAILABILITY_BOND - 300e6);
        assertEq(usdc.balanceOf(address(escrow)), 0);
        assertEq(escrow.bondOf(BondEscrow.Kind.Availability), 2 * AVAILABILITY_BOND);
        assertEq(escrow.bondOf(BondEscrow.Kind.Price), PRICE_BOND, "the other kinds keep their multipliers");
    }

    function test_AnInconclusiveChallengeForfeitsItsShareAndReturnsTheRest() public {
        (uint256 id,) = _challenge(prices, challenger, BondEscrow.Kind.Price);
        vm.expectEmit(address(escrow));
        emit BondEscrow.BondSettled(id, BondEscrow.Outcome.Inconclusive, 20_000e6, 5_000e6);
        assertEq(prices.settle(id, BondEscrow.Outcome.Inconclusive), 5_000e6);
        assertEq(escrow.claimable(challenger), 20_000e6);
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Price), 2);

        // The forfeit rounds up, so a challenge never forfeits less than its share.
        BondEscrow odd = new BondEscrow(usdc, address(standIn), 7, 7, 7, 2_000);
        TestBondDispute dispute = new TestBondDispute(Staking(address(0)), odd);
        standIn.name(address(dispute), true);
        usdc.mint(challenger, 7);
        vm.startPrank(challenger);
        usdc.approve(address(dispute), 7);
        (uint256 oddId,) = dispute.challenge(BondEscrow.Kind.Replay);
        vm.stopPrank();
        assertEq(dispute.settle(oddId, BondEscrow.Outcome.Inconclusive), 2);
        assertEq(odd.claimable(challenger), 5);
    }

    function test_OnlyTheDisputeContractThatPostedABondSettlesAndPaysIt() public {
        (uint256 id,) = _challenge(prices, challenger, BondEscrow.Kind.Price);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NotHolder.selector, id, address(availability)));
        availability.settle(id, BondEscrow.Outcome.Lost);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NotHolder.selector, id, address(this)));
        escrow.settle(id, BondEscrow.Outcome.Won);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NotHolder.selector, 99, address(prices)));
        prices.settle(99, BondEscrow.Outcome.Won);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NotSettled.selector, id));
        prices.pay(id, publisher, 1);

        prices.settle(id, BondEscrow.Outcome.Lost);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NotOpen.selector, id));
        prices.settle(id, BondEscrow.Outcome.Won);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NotHolder.selector, id, address(availability)));
        availability.pay(id, publisher, 1);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InsufficientForfeit.selector, PRICE_BOND, 0));
        prices.pay(id, publisher, 0);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InsufficientForfeit.selector, PRICE_BOND, PRICE_BOND + 1));
        prices.pay(id, publisher, PRICE_BOND + 1);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InvalidRecipient.selector, address(0)));
        prices.pay(id, address(0), 1);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InvalidRecipient.selector, address(escrow)));
        prices.pay(id, address(escrow), 1);
    }

    /// Each bond pays only from its own forfeit, whatever other bonds hold.
    function test_OneDisputesFundsNeverPayAnother() public {
        (uint256 first,) = _challenge(prices, challenger, BondEscrow.Kind.Price);
        (uint256 second,) = _challenge(prices, makeAddr("second challenger"), BondEscrow.Kind.Price);
        prices.settle(first, BondEscrow.Outcome.Lost);
        prices.settle(second, BondEscrow.Outcome.Lost);
        prices.pay(first, publisher, PRICE_BOND);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InsufficientForfeit.selector, 0, 1));
        prices.pay(first, publisher, 1);
        (,,,,, uint256 unpaid) = escrow.bonds(second);
        assertEq(unpaid, PRICE_BOND, "the second still holds all its forfeit");
    }

    /// A bond keeps the amount it was posted at, and an inconclusive one forfeits its share of that amount.
    function test_ABondKeepsWhatItWasPostedAt() public {
        (uint256 first,) = _challenge(prices, challenger, BondEscrow.Kind.Price);
        _lose(prices, BondEscrow.Kind.Price);
        assertEq(escrow.bondOf(BondEscrow.Kind.Price), 2 * PRICE_BOND);
        assertEq(prices.settle(first, BondEscrow.Outcome.Inconclusive), PRICE_BOND / 5);
        assertEq(escrow.claimable(challenger), PRICE_BOND - PRICE_BOND / 5);
        assertEq(escrow.bondOf(BondEscrow.Kind.Price), 4 * PRICE_BOND);
    }

    /// A dispute contract the vault no longer names still settles and pays out the bonds it holds.
    function test_ABondSettlesWhateverTheVaultNowAnswers() public {
        (uint256 id,) = _challenge(prices, challenger, BondEscrow.Kind.Price);
        standIn.name(address(prices), false);
        prices.settle(id, BondEscrow.Outcome.Lost);
        prices.pay(id, publisher, PRICE_BOND);
        assertEq(escrow.claimable(publisher), PRICE_BOND);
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
        // A loss 20 days into the next period doubles the halved multiplier and restarts the period.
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

    function test_TheMultiplierStopsAtItsMostDoublings() public {
        BondEscrow cheap = new BondEscrow(usdc, address(standIn), 1, 1, 1, 10_000);
        TestBondDispute dispute = new TestBondDispute(Staking(address(0)), cheap);
        standIn.name(address(dispute), true);
        for (uint256 i = 0; i < 66; ++i) {
            uint256 bond = cheap.bondOf(BondEscrow.Kind.Price);
            usdc.mint(address(this), bond);
            usdc.approve(address(dispute), bond);
            (uint256 id,) = dispute.challenge(BondEscrow.Kind.Price);
            dispute.settle(id, BondEscrow.Outcome.Lost);
        }
        assertEq(cheap.multiplierOf(BondEscrow.Kind.Price), 1 << 64);
        assertEq(cheap.bondOf(BondEscrow.Kind.Price), 1 << 64);
        vm.warp(block.timestamp + 30 days);
        assertEq(cheap.multiplierOf(BondEscrow.Kind.Price), 1 << 63);
    }

    function test_AClaimPaysItsRecipientOnce() public {
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NothingToClaim.selector, challenger));
        escrow.claim(challenger);
        (uint256 id,) = _challenge(prices, challenger, BondEscrow.Kind.Price);
        prices.settle(id, BondEscrow.Outcome.Won);
        vm.expectEmit(address(escrow));
        emit BondEscrow.Claimed(challenger, PRICE_BOND);
        vm.prank(publisher);
        assertEq(escrow.claim(challenger), PRICE_BOND);
        assertEq(usdc.balanceOf(challenger), PRICE_BOND);
        assertEq(usdc.balanceOf(publisher), 0);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NothingToClaim.selector, challenger));
        escrow.claim(challenger);
    }
}
