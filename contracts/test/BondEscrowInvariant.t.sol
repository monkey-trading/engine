// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";

import {BondEscrow} from "../src/BondEscrow.sol";
import {Staking} from "../src/Staking.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {TestBondDispute} from "./mocks/TestBondDispute.sol";
import {BondEscrowTest} from "./helpers/BondEscrowTest.sol";

/// @notice Random challenges of every kind through two dispute contracts, settled with every outcome, their forfeits
/// paid out in parts, claims and time passing, counting what went in and out, and trying to pay past a forfeit or
/// settle another dispute contract's bond.
contract BondEscrowHandler is Test {
    BondEscrow internal escrow;
    MockUSDC internal usdc;
    TestBondDispute[2] internal disputes;
    address[3] internal payers;
    address[3] internal winners;

    /// @notice USDC base units posted, returned to payers, forfeited, paid out of forfeits and claimed.
    uint256 public posted;
    uint256 public returned;
    uint256 public forfeited;
    uint256 public paid;
    uint256 public claimed;
    /// @notice USDC base units held by bonds not yet settled.
    uint256 public open;
    /// @notice Payments past a bond's forfeit, and settlements or payments of a bond by a dispute contract that did
    /// not post it, that went through.
    uint256 public breaches;

    uint256[] internal ids;
    mapping(uint256 id => TestBondDispute) internal holderOf;
    mapping(uint256 id => uint256) internal postedMultiple;
    mapping(uint256 id => uint256) internal forfeitOf;
    mapping(uint256 id => uint256) internal paidOf;

    /// @dev Each kind's multiplier as the rule sets it: the multiple its last loss set, and when.
    uint256[3] public setMultiple;
    uint256[3] public setAt;

    constructor(BondEscrow escrow_, address[3] memory payers_, address[3] memory winners_) {
        escrow = escrow_;
        usdc = MockUSDC(address(escrow_.usdc()));
        disputes =
            [new TestBondDispute(Staking(address(0)), escrow_), new TestBondDispute(Staking(address(0)), escrow_)];
        payers = payers_;
        winners = winners_;
        setMultiple = [uint256(1), 1, 1];
        setAt = [block.timestamp, block.timestamp, block.timestamp];
    }

    function dispute(uint256 i) external view returns (TestBondDispute) {
        return disputes[i];
    }

    function bondCount() external view returns (uint256) {
        return ids.length;
    }

    function bondAt(uint256 i) external view returns (uint256 id, uint256 forfeit, uint256 paidOut) {
        id = ids[i];
        return (id, forfeitOf[id], paidOf[id]);
    }

    function challenge(uint256 disputeSeed, uint256 payerSeed, uint256 kindSeed) external {
        BondEscrow.Kind kind = BondEscrow.Kind(kindSeed % 3);
        address payer = payers[payerSeed % 3];
        TestBondDispute holder = disputes[disputeSeed % 2];
        uint256 bond = escrow.bondOf(kind);
        uint256 multiple = multiplierNow(uint256(kind));
        usdc.mint(payer, bond);
        vm.startPrank(payer);
        usdc.approve(address(holder), bond);
        (uint256 id, uint256 amount) = holder.challenge(kind);
        vm.stopPrank();
        ids.push(id);
        holderOf[id] = holder;
        postedMultiple[id] = multiple;
        posted += amount;
        open += amount;
    }

    function settle(uint256 bondSeed, uint256 outcomeSeed) external {
        if (ids.length == 0) return;
        uint256 id = ids[bondSeed % ids.length];
        (, BondEscrow.Kind kind, BondEscrow.Status status,,, uint256 amount,) = escrow.bonds(id);
        if (status != BondEscrow.Status.Open) return;
        TestBondDispute holder = holderOf[id];
        try _other(holder).settle(id, BondEscrow.Outcome.Won) {
            ++breaches;
        } catch {}
        BondEscrow.Outcome outcome = BondEscrow.Outcome(outcomeSeed % 3);
        uint256 forfeit = holder.settle(id, outcome);
        open -= amount;
        forfeited += forfeit;
        returned += amount - forfeit;
        forfeitOf[id] = forfeit;
        // A loss sets the multiplier to twice the one its bond was posted at, up to the cap, unless the one in force is
        // higher, and restarts the halving period either way.
        if (outcome != BondEscrow.Outcome.Won) {
            uint256 raised = postedMultiple[id] << 1;
            if (raised > escrow.maxMultiple()) raised = escrow.maxMultiple();
            uint256 inForce = multiplierNow(uint256(kind));
            setMultiple[uint256(kind)] = raised > inForce ? raised : inForce;
            setAt[uint256(kind)] = block.timestamp;
        }
    }

    function pay(uint256 bondSeed, uint256 winnerSeed, uint256 amount) external {
        if (ids.length == 0) return;
        uint256 id = ids[bondSeed % ids.length];
        (,, BondEscrow.Status status,,,, uint256 unpaid) = escrow.bonds(id);
        if (status != BondEscrow.Status.Settled) return;
        TestBondDispute holder = holderOf[id];
        address winner = winners[winnerSeed % 3];
        try holder.pay(id, winner, unpaid + 1) {
            ++breaches;
        } catch {}
        if (unpaid == 0) return;
        try _other(holder).pay(id, winner, 1) {
            ++breaches;
        } catch {}
        amount = bound(amount, 1, unpaid);
        holder.pay(id, winner, amount);
        paid += amount;
        paidOf[id] += amount;
    }

    function claim(uint256 seed) external {
        address recipient = seed % 2 == 0 ? payers[(seed / 2) % 3] : winners[(seed / 2) % 3];
        if (escrow.claimable(recipient) == 0) return;
        claimed += escrow.claim(recipient);
    }

    function warp(uint256 by) external {
        vm.warp(block.timestamp + bound(by, 1, 40 days));
    }

    /// @notice `kind`'s multiplier as the rule gives it now.
    function multiplierNow(uint256 kind) public view returns (uint256) {
        uint256 halvings = (block.timestamp - setAt[kind]) / 30 days;
        uint256 multiple = halvings >= 64 ? 0 : setMultiple[kind] >> halvings;
        return multiple == 0 ? 1 : multiple;
    }

    function _other(TestBondDispute holder) private view returns (TestBondDispute) {
        return holder == disputes[0] ? disputes[1] : disputes[0];
    }
}

/// @notice Whatever is posted, settled, paid and claimed, the escrow holds exactly the open bonds, the forfeits not
/// yet paid out and the credits not yet claimed; every bond posted is returned, paid out or still held; no bond pays
/// more than it forfeited or is touched by another dispute contract; and each multiplier follows its rule.
contract BondEscrowInvariantTest is BondEscrowTest {
    BondEscrowHandler internal handler;
    address[3] internal payers;
    address[3] internal winners;

    function setUp() public {
        _deployEscrow();
        payers = [makeAddr("payer 0"), makeAddr("payer 1"), makeAddr("payer 2")];
        winners = [makeAddr("winner 0"), makeAddr("winner 1"), payers[0]];
        handler = new BondEscrowHandler(escrow, payers, winners);
        standIn.name(address(handler.dispute(0)), true);
        standIn.name(address(handler.dispute(1)), true);
        targetContract(address(handler));
    }

    function invariant_TheEscrowHoldsExactlyWhatItOwes() public view {
        uint256 unpaid = handler.forfeited() - handler.paid();
        assertEq(usdc.balanceOf(address(escrow)), handler.open() + unpaid + _claimable());
    }

    function invariant_EveryBondPostedIsReturnedPaidOutOrStillHeld() public view {
        uint256 unpaid = handler.forfeited() - handler.paid();
        assertEq(handler.posted(), handler.returned() + handler.paid() + unpaid + handler.open());
        assertEq(handler.claimed() + _claimable(), handler.returned() + handler.paid());
        assertEq(usdc.balanceOf(address(escrow)) + handler.claimed(), handler.posted());
    }

    function invariant_NoBondPaysMoreThanItForfeitedOrAnswersAnotherDisputeContract() public view {
        assertEq(handler.breaches(), 0);
        uint256 unpaid;
        for (uint256 i = 0; i < handler.bondCount(); ++i) {
            (uint256 id, uint256 forfeit, uint256 paidOut) = handler.bondAt(i);
            (,, BondEscrow.Status status,,, uint256 amount, uint256 left) = escrow.bonds(id);
            assertLe(forfeit, amount);
            if (status == BondEscrow.Status.Settled) assertEq(left + paidOut, forfeit);
            unpaid += left;
        }
        assertEq(unpaid, handler.forfeited() - handler.paid());
    }

    function invariant_EachMultiplierFollowsItsRule() public view {
        for (uint256 kind = 0; kind < 3; ++kind) {
            assertEq(escrow.multiplierOf(BondEscrow.Kind(kind)), handler.multiplierNow(kind));
        }
    }

    /// @dev Every credit not yet claimed: the recipients are the handler's payers and winners.
    function _claimable() private view returns (uint256 total) {
        for (uint256 i = 0; i < 3; ++i) {
            total += escrow.claimable(payers[i]);
            if (winners[i] != payers[0]) total += escrow.claimable(winners[i]);
        }
    }
}
