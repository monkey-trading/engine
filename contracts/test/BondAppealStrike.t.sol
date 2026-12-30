// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {BondAppeal} from "../src/BondAppeal.sol";
import {BondEscrow} from "../src/BondEscrow.sol";
import {FaultProof} from "../src/FaultProof.sol";
import {PriceVote} from "../src/PriceVote.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {PriceVoteTermsStandIn} from "./mocks/PriceVoteTermsStandIn.sol";
import {StrikeTest} from "./helpers/StrikeTest.sol";

/// An appeal of the half of a self-bond that a fault proof holds. A paid strike slashes alice's whole self-bond into
/// the fault proof, which holds half for her appeal and keeps the rest as the epoch's reward. Whatever the appeal
/// decides, the reward pays the prover's recipient once its time has come. An upheld appeal returns the held half to
/// alice, and a rejected one burns it.
contract BondAppealStrikeTest is StrikeTest {
    uint256 internal constant PRICE_BOND = 25_000e6;
    uint64 internal constant PERIOD = 1 hours;

    address internal appealDeployer = makeAddr("appeal deployer");
    address internal voter = makeAddr("voter");

    BondAppeal internal appeals;
    MockUSDC internal usdc;

    function setUp() public override {
        super.setUp();
        usdc = MockUSDC(address(vault.usdc()));
        BondEscrow escrow = new BondEscrow(usdc, address(vault), 5_000e6, PRICE_BOND, 25_000e6, 2_000, 8, 30 days);
        // The vault names no holds, so no price vote can be deployed over it. A stand-in gives the appeal its terms.
        PriceVoteTermsStandIn terms =
            new PriceVoteTermsStandIn(vault, escrow, PriceVote.Terms(PERIOD, PERIOD, 2_000, 1_000));
        vm.prank(appealDeployer);
        appeals = new BondAppeal(vault, PriceVote(address(terms)), 7 days);
        _stake(voter, 1_000_000e18);
        usdc.mint(alice, PRICE_BOND);
        vm.prank(alice);
        usdc.approve(address(appeals), PRICE_BOND);
    }

    function test_theProversHalfPaysWhenTheAppealIsUpheld() public {
        _strike();
        uint256 before = monkey.balanceOf(alice);
        _appeal(BondAppeal.Answer.Uphold);
        assertEq(monkey.balanceOf(alice) - before, MIN_BOND / 2, "the held half returns to alice");
        assertEq(_settle(1), payee);
        assertEq(monkey.balanceOf(payee), MIN_BOND / 2, "the reward pays in full");
        assertEq(monkey.balanceOf(address(faultProof)), 0);
    }

    function test_theProversHalfPaysWhenTheAppealIsRejected() public {
        _strike();
        uint256 supply = monkey.totalSupply();
        _appeal(BondAppeal.Answer.Reject);
        assertEq(supply - monkey.totalSupply(), MIN_BOND / 2, "the held half burned");
        assertEq(_settle(1), payee);
        assertEq(monkey.balanceOf(payee), MIN_BOND / 2, "the reward pays in full");
        assertEq(monkey.balanceOf(address(faultProof)), 0);
    }

    function test_theProversHalfPaysBeforeTheHeldHalfIsAppealed() public {
        _strike();
        assertEq(_settle(1), payee, "the reward settles with the held half still held");
        assertEq(monkey.balanceOf(payee), MIN_BOND / 2);
        assertEq(monkey.balanceOf(address(faultProof)), MIN_BOND / 2, "only the held half stays");
        uint256 before = monkey.balanceOf(alice);
        _appeal(BondAppeal.Answer.Uphold);
        assertEq(monkey.balanceOf(alice) - before, MIN_BOND / 2, "an appeal after the reward still returns it");
        assertEq(monkey.balanceOf(address(faultProof)), 0);
    }

    /// @dev A paid strike of two artefacts naming alice at seq 40, committed from an earlier block.
    function _strike() internal {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) =
            (_signed(_checkpoint(40, "root")), _v2(_headAt(40, keccak256("another prefix"))));
        _commit(a, b, payee);
        (, address member, uint256 taken) = faultProof.strike(a, b, payee);
        assertEq(member, alice);
        assertEq(taken, MIN_BOND);
        assertEq(faultProof.holdOf(1).amount, MIN_BOND / 2, "half held");
    }

    /// @dev Alice appeals hold 1 of the fault proof, and the voter answers `answer`; the appeal is then resolved.
    function _appeal(BondAppeal.Answer answer) internal {
        uint256 id = _open();
        _vote(id, answer);
        appeals.resolve(id);
    }

    function _open() internal returns (uint256 id) {
        vm.warp(block.timestamp + 1);
        ARB.setBlockNumber(ARB.arbBlockNumber() + 1);
        vm.prank(alice);
        id = appeals.appeal(address(faultProof), 1, BondAppeal.Grounds.ReleaseBug, PRICE_BOND);
    }

    function _vote(uint256 id, BondAppeal.Answer answer) internal {
        bytes32 salt = keccak256(abi.encode(id, voter));
        bytes32 commitment = appeals.commitmentOf(id, voter, answer, salt);
        vm.prank(voter);
        appeals.commit(id, commitment);
        vm.warp(block.timestamp + PERIOD);
        vm.prank(voter);
        appeals.reveal(id, answer, salt);
        vm.warp(block.timestamp + PERIOD);
    }

    function _moreDisputes() internal override returns (address[] memory more) {
        more = new address[](1);
        more[0] = vm.computeCreateAddress(appealDeployer, vm.getNonce(appealDeployer));
    }
}
