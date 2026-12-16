// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Vm} from "forge-std/Vm.sol";
import {OperatorRegistry} from "../src/OperatorRegistry.sol";
import {OperatorSchedule} from "../src/OperatorSchedule.sol";
import {ParameterVote} from "../src/ParameterVote.sol";
import {RegistryLens} from "../src/RegistryLens.sol";
import {Vault} from "../src/Vault.sol";
import {RegistryTest} from "./helpers/RegistryTest.sol";
import {ScheduleTest} from "./helpers/ScheduleTest.sol";

/// Eligibility is a share of the votes of the listed candidates a close may take by votes, and the quorum a
/// share of the votes for listed candidates, so stake that votes for no listed candidate moves no close. At
/// the launch parameters (14-day epoch, one-day margin, 1% eligibility, 25% quorum), three members hold 130k
/// of votes beside 200k of stake that votes for no one, and an outsider stakes millions through a close.
contract UndelegatedStakeTest is ScheduleTest {
    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");
    address internal carol = makeAddr("carol");
    address internal dave = makeAddr("dave");
    address internal erin = makeAddr("erin");
    address internal holders = makeAddr("holders");
    address internal outsider = makeAddr("outsider");
    address internal nobody = makeAddr("nobody");

    ParameterVote internal votes;
    uint64 internal carolsTurn;

    function setUp() public {
        _deploySchedule();
        votes = new ParameterVote(schedule, 3 days, 1 hours);
        OperatorRegistry.Parameters memory launch = _parameters();
        (launch.epochLength, launch.finalityMargin, launch.eligibilityBps, launch.quorumBps) =
        (14 days, 1 days, 100, 2_500);
        _govern(address(registry), abi.encodeCall(OperatorRegistry.setParameters, (launch)));

        _candidate(alice, 60_000e18, 1);
        _candidate(bob, 40_000e18, 2);
        _candidate(carol, 30_000e18, 3);
        _delegate(alice, alice);
        _delegate(bob, bob);
        _delegate(carol, carol);
        // Erin is listed with no standby key, so a close cannot take her by votes.
        RegistryTest._candidate(erin, MIN_BOND, 5);
        _stake(holders, 200_000e18);
        _setRotation(true);
        _closeNext();
        _warpToEffect(1);
        (address[] memory members,) = _members(1);
        assertEq(members.length, 3);

        carolsTurn = _nextTurn() + 1;
        _relayPicking(carolsTurn, 1, carol);
        assertEq(_draw(carolsTurn), carol);
        vm.warp(schedule.boundary(carolsTurn));
        assertEq(_inEffect(), carol);
    }

    /// @dev Stakes `amount` for the outsider and delegates it to `candidate`, unless that is zero.
    function _stakeFor(uint256 amount, address candidate) internal {
        _stake(outsider, amount);
        if (candidate != address(0)) _delegate(outsider, candidate);
    }

    /// @dev Closes the open epoch and has the outsider start unstaking all it staked: the stake is in place
    /// only at the close.
    function _closeAndLeave() internal returns (uint32 setId) {
        _closeNext();
        setId = schedule.setCount();
        uint256 staked = staking.stakes(outsider);
        vm.prank(outsider);
        staking.startUnstake(staked);
    }

    function _members(uint32 setId) internal view returns (address[] memory members, uint256[] memory weights) {
        (,, members, weights) = schedule.setOf(setId);
    }

    function _warpToEffect(uint32 setId) internal {
        (, uint64 effectiveAt,,) = schedule.setOf(setId);
        vm.warp(effectiveAt);
        assertEq(schedule.currentSetId(), setId);
    }

    /// @dev Asserts that set `setId` holds alice, bob and carol at their own votes.
    function _assertTheThreeAtTheirVotes(uint32 setId) internal view {
        (address[] memory members, uint256[] memory weights) = _members(setId);
        assertEq(members.length, 3, "every member stays");
        (address[3] memory expected, uint256[3] memory stakes) =
            ([alice, bob, carol], [uint256(60_000e18), 40_000e18, 30_000e18]);
        for (uint256 i = 0; i < 3; ++i) {
            assertEq(members[i], expected[i]);
            assertEq(weights[i], stakes[i]);
        }
    }

    /// @dev Asserts that alice's proposal does not pass on her weight alone.
    function _assertAliceAlonePassesNothing() internal {
        vm.prank(alice);
        uint256 id = votes.propose(abi.encode("a governed command"), false);
        (ParameterVote.Proposal memory proposal,) = votes.proposalOf(id);
        assertFalse(proposal.passed, "alice alone passes nothing");
    }

    /// 6M of undelegated stake at a close, a hundred times alice's votes, leaves every member eligible and
    /// the quorum met: the set stays whole, turns are drawn from it, and no member passes a vote alone.
    function test_UndelegatedStakeAtACloseLeavesTheSetWhole() public {
        _stakeFor(6_000_000e18, address(0));
        assertTrue(registry.isEligible(carol), "carol keeps 23% of the votes a close may take");
        uint32 setId = _closeAndLeave();
        _assertTheThreeAtTheirVotes(setId);
        _warpToEffect(setId);
        uint64 next = _nextTurn() + 1;
        _relayPicking(next, setId, bob);
        assertEq(_draw(next), bob, "the set draws turns");
        _assertAliceAlonePassesNothing();
    }

    /// 4.67M of undelegated stake, which once left alice alone in the set, leaves bob and carol in it.
    function test_UndelegatedStakeTunedToTheTopMemberLeavesEveryMember() public {
        _stakeFor(4_670_000e18, address(0));
        assertTrue(registry.isEligible(carol));
        uint32 setId = _closeAndLeave();
        _assertTheThreeAtTheirVotes(setId);
        _warpToEffect(setId);
        _assertAliceAlonePassesNothing();
    }

    /// 1M of undelegated stake keeps no close under the quorum: dave, with more votes than any member,
    /// joins the set.
    function test_UndelegatedStakeKeepsNoCandidateOut() public {
        _candidate(dave, 100_000e18, 4);
        _delegate(dave, dave);
        _stakeFor(1_000_000e18, address(0));
        uint32 setId = _closeAndLeave();
        (address[] memory members,) = _members(setId);
        assertEq(members.length, 4);
        assertEq(members[3], dave, "dave joins by his votes");
    }

    /// Stake delegated to an address no listing names votes for no one either.
    function test_StakeDelegatedToNoListedCandidateMovesNoClose() public {
        _stakeFor(6_000_000e18, nobody);
        assertTrue(registry.isEligible(carol));
        uint32 setId = _closeAndLeave();
        _assertTheThreeAtTheirVotes(setId);
    }

    /// Votes for a listed candidate a close cannot take by votes, erin with no standby key, count toward the
    /// quorum's total only: the close falls under the quorum and carries the set whole, every member still
    /// eligible, and erin, never a member, takes no place in it.
    function test_VotesForACandidateACloseCannotTakeOnlyHoldTheSet() public {
        _candidate(dave, 100_000e18, 4);
        _delegate(dave, dave);
        _stakeFor(6_000_000e18, erin);
        assertTrue(registry.isEligible(carol), "erin's votes are no part of the votes a close may take");
        vm.recordLogs();
        uint32 setId = _closeAndLeave();
        _assertTheThreeAtTheirVotes(setId);
        (bool quorum,) = _adopted();
        assertFalse(quorum, "230k of 6.23M is under the quorum");
    }

    /// Votes for a candidate a close may take but outside the set, dave with 5.9M, put every member under
    /// the eligibility share, and 20M for erin hold the close under the quorum, so it adopts no one by votes:
    /// it then measures no member against the votes of others and carries the set whole.
    function test_VotesSplitToHoldACloseUnderTheQuorumLeaveTheSetWhole() public {
        _candidate(dave, MIN_BOND, 4);
        _stake(outsider, 25_900_000e18);
        vm.startPrank(outsider);
        staking.delegate(dave, 5_900_000e18);
        staking.delegate(erin, 20_000_000e18);
        vm.stopPrank();
        assertFalse(registry.isEligible(alice), "60k is under 1% of the 6.03M a close may take");
        vm.recordLogs();
        uint32 setId = _closeAndLeave();
        (bool quorum,) = _adopted();
        assertFalse(quorum, "5.9M of 26.03M is under the quorum");
        _assertTheThreeAtTheirVotes(setId);
    }

    /// The boundary of the rule: votes for a member a close may take by votes are votes, so 6M delegated to
    /// bob makes him the whole set, at his votes, with the quorum.
    function test_VotesForAMemberACloseMayTakeMoveEveryShare() public {
        _stakeFor(6_000_000e18, bob);
        vm.recordLogs();
        uint32 setId = _closeAndLeave();
        (bool quorum,) = _adopted();
        assertTrue(quorum);
        (address[] memory members, uint256[] memory weights) = _members(setId);
        assertEq(members.length, 1);
        assertEq(members[0], bob);
        assertEq(weights[0], 6_040_000e18);
    }

    /// The lens reads each listed candidate's eligibility as the registry does, once the votes for listed
    /// candidates and the stake beside them change in each way the rule counts or passes over.
    function test_TheLensReadsEligibilityAsTheRegistryDoes() public {
        RegistryLens lens = new RegistryLens(registry);
        _assertTheLensAgrees(lens);
        _stake(outsider, 6_000_000e18);
        _assertTheLensAgrees(lens);
        _delegate(outsider, erin);
        _assertTheLensAgrees(lens);
        vm.prank(outsider);
        staking.redelegate(erin, bob, 6_000_000e18);
        _assertTheLensAgrees(lens);
        OperatorRegistry.Parameters memory raised = _parameters();
        (raised.epochLength, raised.finalityMargin, raised.eligibilityBps, raised.quorumBps, raised.minSelfBond) =
        (14 days, 1 days, 100, 2_500, MIN_BOND + 1);
        _govern(address(registry), abi.encodeCall(OperatorRegistry.setParameters, (raised)));
        _assertTheLensAgrees(lens);
    }

    function _assertTheLensAgrees(RegistryLens lens) internal view {
        RegistryLens.Row[] memory rows = lens.candidates(0, registry.candidateCount());
        assertEq(rows.length, 4);
        for (uint256 i = 0; i < rows.length; ++i) {
            assertEq(rows[i].eligible, registry.isEligible(rows[i].candidate));
        }
    }

    /// @dev The quorum flag and member count of the last `RotationSetAdopted` recorded.
    function _adopted() internal returns (bool quorum, uint256 count) {
        Vm.Log[] memory logs = vm.getRecordedLogs();
        for (uint256 i = 0; i < logs.length; ++i) {
            if (logs[i].emitter != address(schedule)) continue;
            if (logs[i].topics[0] != OperatorSchedule.RotationSetAdopted.selector) continue;
            address[] memory members;
            (, quorum, members,,,) =
                abi.decode(logs[i].data, (uint64, bool, address[], address[], bytes32[], uint256[]));
            count = members.length;
        }
    }
}

/// The same rule while the registry elects: stake that votes for no listed candidate neither blocks an
/// election nor the liveness promotion of a standby, and a candidate with no votes is never eligible.
contract UndelegatedStakeElectionTest is RegistryTest {
    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");
    address internal outsider = makeAddr("outsider");

    function setUp() public {
        _deployRegistry();
        _govern(
            address(registry),
            abi.encodeCall(OperatorRegistry.setCustody, (address(vault), OperatorSchedule(address(0))))
        );
        _govern(address(vault), abi.encodeCall(Vault.setRegistry, (address(registry))));
        _candidate(alice, 30_000e18, 1);
        _candidate(bob, 20_000e18, 2);
        _delegate(alice, alice);
        _delegate(bob, bob);
        _setRotation(true);
        _stake(outsider, 10_000_000e18);
    }

    function test_UndelegatedStakeBlocksNoElection() public {
        _closeNext();
        assertEq(registry.pendingElection().candidate, alice);
    }

    function test_UndelegatedStakeBlocksNoPromotion() public {
        vm.warp(block.timestamp + LIVENESS);
        registry.promote();
        assertEq(registry.pendingElection().candidate, alice);
        assertTrue(registry.pendingPromotion());
    }

    /// With every delegation taken back, no candidate has a vote: none is eligible, a close elects no one,
    /// and the liveness rule finds no standby.
    function test_ACandidateWithNoVotesIsNeverEligible() public {
        vm.prank(alice);
        staking.undelegate(alice, 30_000e18);
        vm.prank(bob);
        staking.undelegate(bob, 20_000e18);
        assertFalse(registry.isEligible(alice));
        assertFalse(registry.isEligible(bob));
        _closeNext();
        assertEq(registry.pendingElection().effectiveAt, 0);
        vm.warp(block.timestamp + LIVENESS);
        vm.expectRevert(OperatorRegistry.NoQualifiedStandby.selector);
        registry.promote();
    }
}

/// A listed candidate whose self-bond a raised minimum leaves short is no candidate a close may take by votes:
/// its votes are no part of the votes any eligibility share is of, and no close adopts it, as the lens reads too.
/// Alice, carol and dave bond twice the old minimum and bob the old minimum, and the minimum then doubles.
contract UnderBondedVotesTest is ScheduleTest {
    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");
    address internal carol = makeAddr("carol");
    address internal dave = makeAddr("dave");
    address internal outsider = makeAddr("outsider");

    OperatorRegistry.Parameters internal launch;

    function setUp() public {
        _deploySchedule();
        launch = _parameters();
        (launch.epochLength, launch.finalityMargin, launch.eligibilityBps, launch.quorumBps) =
        (14 days, 1 days, 100, 2_500);
        _govern(address(registry), abi.encodeCall(OperatorRegistry.setParameters, (launch)));
        _bonded(alice, 60_000e18, 1);
        _candidate(bob, 40_000e18, 2);
        _delegate(bob, bob);
        _bonded(carol, 30_000e18, 3);
        _bonded(dave, 20_000e18, 4);
        _setRotation(true);
        _closeNext();
        (,, address[] memory members,) = schedule.setOf(1);
        assertEq(members.length, 4);
        launch.minSelfBond = 2 * MIN_BOND;
        _govern(address(registry), abi.encodeCall(OperatorRegistry.setParameters, (launch)));
        assertTrue(registry.isListed(bob) && schedule.promotable(bob) != address(0), "bob stays listed and keyed");
    }

    /// @dev Registers `candidate` with a self-bond of twice the old minimum on release `seed`, which the
    /// timelock approves, with a standby key, and delegates its stake to itself.
    function _bonded(address candidate, uint256 stake, uint256 seed) internal {
        _stake(candidate, stake);
        bytes memory authorization = _authorization(candidate);
        vm.prank(candidate);
        registry.register(_registration(_key(candidate), 2 * MIN_BOND, seed), authorization, "");
        _govern(
            address(registry),
            abi.encodeCall(OperatorRegistry.setReleaseApproval, (candidate, _digest(seed), CONFIG, true))
        );
        _registerStandby(candidate);
        _delegate(candidate, candidate);
    }

    function _members(uint32 setId) internal view returns (address[] memory members) {
        (,, members,) = schedule.setOf(setId);
    }

    /// A quorum close takes alice, carol and dave by their votes, and not bob, keyed and listed but bonded
    /// under the minimum.
    function test_AQuorumCloseTakesNoUnderBondedCandidate() public {
        _closeNext();
        address[] memory members = _members(schedule.setCount());
        assertEq(members.length, 3);
        (address[3] memory expected) = [alice, carol, dave];
        for (uint256 i = 0; i < 3; ++i) {
            assertEq(members[i], expected[i]);
        }
    }

    /// 6M delegated to bob leaves alice eligible, her 60k measured against the 110k of alice, carol and
    /// dave alone, in the registry and the lens; the close falls under the quorum and carries the set less
    /// bob.
    function test_AnUnderBondedCandidatesVotesAreNoShareOfAnyEligibility() public {
        _stake(outsider, 6_000_000e18);
        _delegate(outsider, bob);
        assertTrue(registry.isEligible(alice));
        assertFalse(registry.isEligible(bob));
        RegistryLens.Row[] memory rows = new RegistryLens(registry).candidates(0, registry.candidateCount());
        assertEq(rows.length, 4);
        for (uint256 i = 0; i < rows.length; ++i) {
            assertEq(rows[i].eligible, registry.isEligible(rows[i].candidate), "the lens reads as the registry");
        }
        _closeNext();
        address[] memory members = _members(schedule.setCount());
        assertEq(members.length, 3);
        (address[3] memory expected) = [alice, carol, dave];
        for (uint256 i = 0; i < 3; ++i) {
            assertEq(members[i], expected[i]);
        }
    }
}
