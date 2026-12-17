// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {IERC20Errors} from "@openzeppelin-contracts/interfaces/draft-IERC6093.sol";

import {BondEscrow} from "../src/BondEscrow.sol";
import {IDisputeContracts, Staking} from "../src/Staking.sol";
import {DisputeVaultStandIn} from "./mocks/DisputeVaultStandIn.sol";
import {FeeOnTransferToken} from "./mocks/FeeOnTransferToken.sol";
import {SenderFeeToken} from "./mocks/SenderFeeToken.sol";
import {TestBondDispute} from "./mocks/TestBondDispute.sol";
import {BondEscrowTest} from "./helpers/BondEscrowTest.sol";

/// Who may post and settle bonds, what each outcome returns and forfeits, and how forfeits are paid and claimed.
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
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InvalidForfeit.selector, 0));
        this.deploy(usdc, address(standIn), 1, 1, 1, 0);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InvalidForfeit.selector, 10_001));
        this.deploy(usdc, address(standIn), 1, 1, 1, 10_001);
        // The cap is a power of two from 2 to 2^64.
        uint256[5] memory badCaps = [uint256(0), 1, 12, 1 << 65, (1 << 64) + 1];
        for (uint256 i = 0; i < badCaps.length; ++i) {
            vm.expectRevert(abi.encodeWithSelector(BondEscrow.InvalidMaxMultiple.selector, badCaps[i]));
            this.deployCapped(1, badCaps[i], HALVING);
        }
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.InvalidHalvingPeriod.selector, 0));
        this.deployCapped(1, 8, 0);
        // A base bond must fit at the cap the escrow is given.
        uint256 fitsEight = type(uint256).max >> 3;
        vm.expectRevert(
            abi.encodeWithSelector(BondEscrow.InvalidBond.selector, BondEscrow.Kind.Availability, fitsEight + 1)
        );
        this.deployCapped(fitsEight + 1, 8, HALVING);
        uint256 fitsMost = type(uint256).max >> 64;
        vm.expectRevert(
            abi.encodeWithSelector(BondEscrow.InvalidBond.selector, BondEscrow.Kind.Availability, fitsMost + 1)
        );
        this.deployCapped(fitsMost + 1, 1 << 64, HALVING);

        BondEscrow largest = this.deployCapped(fitsMost, 1 << 64, HALVING);
        assertEq(largest.baseBond(BondEscrow.Kind.Availability), fitsMost);
        assertEq(largest.maxMultiple(), 1 << 64);
        BondEscrow capped = this.deployCapped(fitsEight, 8, 7 days);
        assertEq(capped.baseBond(BondEscrow.Kind.Replay), fitsEight);
        assertEq(capped.maxMultiple(), 8);
        assertEq(capped.halvingPeriod(), 7 days);
        assertEq(this.deployCapped(1, 2, HALVING).maxMultiple(), 2);
    }

    /// @dev An escrow at the interim cap and halving.
    function deploy(
        IERC20 token,
        address vault,
        uint256 availabilityBond,
        uint256 priceBond,
        uint256 replayBond,
        uint256 forfeitBps
    ) external returns (BondEscrow) {
        return new BondEscrow(token, vault, availabilityBond, priceBond, replayBond, forfeitBps, MAX_MULTIPLE, HALVING);
    }

    /// @dev An escrow with every base bond `base`, a 20% forfeit, `maxMultiple` and `halving`.
    function deployCapped(uint256 base, uint256 maxMultiple, uint256 halving) external returns (BondEscrow) {
        return new BondEscrow(usdc, address(standIn), base, base, base, 2_000, maxMultiple, halving);
    }

    function test_EachKindsBondStartsAtItsBase() public view {
        assertEq(escrow.bondOf(BondEscrow.Kind.Availability), 5_000e6);
        assertEq(escrow.bondOf(BondEscrow.Kind.Price), 25_000e6);
        assertEq(escrow.bondOf(BondEscrow.Kind.Replay), 25_000e6);
        assertEq(escrow.multiplierOf(BondEscrow.Kind.Price), 1);
        assertEq(escrow.vault(), address(standIn));
        assertEq(address(escrow.usdc()), address(usdc));
        assertEq(escrow.inconclusiveForfeitBps(), 2_000);
        assertEq(escrow.maxMultiple(), 8);
        assertEq(escrow.halvingPeriod(), 30 days);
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

        assertEq(usdc.balanceOf(address(escrow)), 0);
    }

    /// An escrow deployed before its vault, at the vault's planned address, takes nothing until the vault exists and
    /// names the dispute contract, and then posts.
    function test_AnEscrowDeployedBeforeItsVaultPostsOnceTheVaultNamesItsDisputeContracts() public {
        address planned = makeAddr("planned vault");
        BondEscrow early = this.deploy(usdc, planned, 1, 1, 1, 1);
        TestBondDispute disputeOfEarly = new TestBondDispute(Staking(address(0)), early);
        usdc.mint(address(this), 2);
        usdc.approve(address(disputeOfEarly), 2);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NotDisputeContract.selector, address(disputeOfEarly)));
        disputeOfEarly.challenge(BondEscrow.Kind.Price);
        assertEq(usdc.balanceOf(address(early)), 0);

        deployCodeTo("DisputeVaultStandIn.sol:DisputeVaultStandIn", abi.encode(makeAddr("signer"), address(0)), planned);
        DisputeVaultStandIn(planned).name(address(disputeOfEarly), true);
        (uint256 id,) = disputeOfEarly.challenge(BondEscrow.Kind.Price);
        assertEq(id, 1);
        assertEq(usdc.balanceOf(address(early)), 1);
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
        (address holder,,,,,,) = escrow.bonds(id);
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
        (
            address holder,
            BondEscrow.Kind kind,
            BondEscrow.Status status,
            uint8 doublings,
            address payer,
            uint256 held,
            uint256 unpaid
        ) = escrow.bonds(id);
        assertEq(holder, address(prices));
        assertEq(uint8(kind), uint8(BondEscrow.Kind.Price));
        assertEq(uint8(status), uint8(BondEscrow.Status.Open));
        assertEq(doublings, 0);
        assertEq(payer, challenger);
        assertEq(held, PRICE_BOND);
        assertEq(unpaid, 0);
        assertEq(usdc.balanceOf(challenger), 0);
        assertEq(usdc.balanceOf(address(escrow)), PRICE_BOND);

        // The escrow takes a bond only from the dispute contract that posts it, never from the payer it names, even
        // one that approved the escrow.
        usdc.mint(challenger, PRICE_BOND);
        vm.prank(challenger);
        usdc.approve(address(escrow), PRICE_BOND);
        vm.prank(address(prices));
        vm.expectRevert(
            abi.encodeWithSelector(IERC20Errors.ERC20InsufficientAllowance.selector, address(escrow), 0, PRICE_BOND)
        );
        escrow.post(BondEscrow.Kind.Price, challenger);
        assertEq(usdc.balanceOf(challenger), PRICE_BOND);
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
        (, TestBondDispute dispute) = _escrowOf(IERC20(address(token)), 100e6, 2_000);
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
        (,, BondEscrow.Status status,,,, uint256 unpaid) = escrow.bonds(id);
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
        emit BondEscrow.MultiplierSet(BondEscrow.Kind.Availability, 2, 2 * AVAILABILITY_BOND);
        assertEq(availability.settle(id, BondEscrow.Outcome.Lost), AVAILABILITY_BOND);
        assertEq(escrow.claimable(challenger), 0);

        vm.expectEmit(address(escrow));
        emit BondEscrow.BondPaid(id, publisher, 300e6);
        availability.pay(id, publisher, 300e6);
        availability.pay(id, operator, AVAILABILITY_BOND - 300e6);
        (,,,,,, uint256 unpaid) = escrow.bonds(id);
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
        (BondEscrow odd, TestBondDispute dispute) = _escrowOf(usdc, 7, 2_000);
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
        (,,,,,, uint256 unpaid) = escrow.bonds(second);
        assertEq(unpaid, PRICE_BOND, "the second still holds all its forfeit");
    }

    /// A dispute contract the vault no longer names still settles and pays out the bonds it holds.
    function test_ABondSettlesWhateverTheVaultNowAnswers() public {
        (uint256 id,) = _challenge(prices, challenger, BondEscrow.Kind.Price);
        standIn.name(address(prices), false);
        prices.settle(id, BondEscrow.Outcome.Lost);
        prices.pay(id, publisher, PRICE_BOND);
        assertEq(escrow.claimable(publisher), PRICE_BOND);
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

    /// A claim pays out only an exact transfer: one its recipient receives less of, or one that takes more from the
    /// escrow, is refused, and the credit and every balance stay as they were for a later claim.
    function test_AClaimThatMovesOtherThanTheCreditIsRefusedAndKeepsIt() public {
        // A fee taken from what the recipient receives: two 50-unit bonds move with no fee, their 100-unit return
        // loses one.
        FeeOnTransferToken shortToken = new FeeOnTransferToken();
        (BondEscrow shortEscrow, TestBondDispute shortDispute) = _escrowOf(IERC20(address(shortToken)), 50, 2_000);
        _returnTwice(IERC20(address(shortToken)), shortEscrow, shortDispute);
        vm.expectRevert(BondEscrow.InexactTransfer.selector);
        shortEscrow.claim(challenger);
        assertEq(shortEscrow.claimable(challenger), 100);
        assertEq(shortToken.balanceOf(address(shortEscrow)), 100);
        assertEq(shortToken.balanceOf(challenger), 0);

        // A fee taken from the sender on top: the escrow, holding a stray unit, would lose 101 for a 100-unit claim.
        SenderFeeToken overToken = new SenderFeeToken();
        (BondEscrow overEscrow, TestBondDispute overDispute) = _escrowOf(IERC20(address(overToken)), 50, 2_000);
        _returnTwice(IERC20(address(overToken)), overEscrow, overDispute);
        overToken.mint(address(overEscrow), 1);
        vm.expectRevert(BondEscrow.InexactTransfer.selector);
        overEscrow.claim(challenger);
        assertEq(overEscrow.claimable(challenger), 100);
        assertEq(overToken.balanceOf(address(overEscrow)), 101);
        assertEq(overToken.balanceOf(challenger), 0);
    }

    /// A transfer the token refuses, as for a blocked recipient, leaves the credit to claim once it goes through.
    function test_ARefusedClaimKeepsItsCreditForALaterClaim() public {
        (uint256 id,) = _challenge(prices, challenger, BondEscrow.Kind.Price);
        prices.settle(id, BondEscrow.Outcome.Won);
        vm.mockCallRevert(address(usdc), abi.encodeCall(IERC20.transfer, (challenger, PRICE_BOND)), "blocked");
        vm.expectRevert("blocked");
        escrow.claim(challenger);
        assertEq(escrow.claimable(challenger), PRICE_BOND);
        assertEq(usdc.balanceOf(address(escrow)), PRICE_BOND);
        vm.clearMockedCalls();
        assertEq(escrow.claim(challenger), PRICE_BOND);
        assertEq(usdc.balanceOf(challenger), PRICE_BOND);
    }

    /// @dev Has `challenger` post two bonds of the price kind through `dispute`, each returned.
    function _returnTwice(IERC20 token, BondEscrow other, TestBondDispute dispute) private {
        uint256 bond = other.bondOf(BondEscrow.Kind.Price);
        for (uint256 i = 0; i < 2; ++i) {
            (bool minted,) = address(token).call(abi.encodeWithSignature("mint(address,uint256)", challenger, bond));
            assertTrue(minted);
            vm.startPrank(challenger);
            token.approve(address(dispute), bond);
            (uint256 id,) = dispute.challenge(BondEscrow.Kind.Price);
            vm.stopPrank();
            dispute.settle(id, BondEscrow.Outcome.Won);
        }
    }
}
