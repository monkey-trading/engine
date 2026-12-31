// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {FaultProof} from "../src/FaultProof.sol";
import {GovernanceRecord} from "../src/GovernanceRecord.sol";
import {LogHeads} from "../src/LogHeads.sol";
import {OperatorSchedule} from "../src/OperatorSchedule.sol";
import {ParameterVote} from "../src/ParameterVote.sol";
import {Vault} from "../src/Vault.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {ScheduleTest} from "./helpers/ScheduleTest.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {checkpointTerms} from "./helpers/CheckpointSigning.sol";
import {Vaults} from "./helpers/Vaults.sol";
import {BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";

/// The record a schedule creates of the vote and fault proof contracts its nodes mirror: created over the
/// schedule and its vault, filled once and only by the registry's timelock, and only with a vote contract
/// over the schedule and a fault proof contract over its vault, neither of which has counted an event.
contract GovernanceRecordTest is ScheduleTest {
    uint64 internal constant NORMAL = 10 days;
    uint64 internal constant FAST = 1 hours;

    address internal stranger = makeAddr("stranger");

    ParameterVote internal votes;
    FaultProof internal faults;
    GovernanceRecord internal record;

    function setUp() public {
        _deploySchedule();
        votes = new ParameterVote(schedule, NORMAL, FAST);
        faults = new FaultProof(vault, BOND_BURN_BPS);
        record = schedule.governanceRecord();
    }

    function test_TheScheduleCreatesItsRecordOverItsVaultWithNothingRecorded() public view {
        assertEq(address(record.schedule()), address(schedule));
        assertEq(address(record.registry()), address(registry));
        assertEq(address(record.vault()), address(logHeads.vault()));
        // The registry names the schedule only with that vault.
        assertEq(address(record.vault()), address(registry.vault()));
        assertEq(address(record.vote()), address(0));
        assertEq(address(record.faultProof()), address(0));
    }

    function test_TheTimelockRecordsTheContractsOnce() public {
        vm.expectEmit(address(record));
        emit GovernanceRecord.GovernanceContractsSet(address(votes), address(faults));
        vm.prank(address(governance));
        record.setGovernanceContracts(votes, faults);
        assertEq(address(record.vote()), address(votes));
        assertEq(address(record.faultProof()), address(faults));

        // Neither other contracts that pass the checks nor the same ones are recorded again.
        ParameterVote laterVote = new ParameterVote(schedule, NORMAL, FAST);
        FaultProof laterFaults = new FaultProof(vault, BOND_BURN_BPS);
        vm.expectRevert(GovernanceRecord.GovernanceContractsRecorded.selector);
        vm.prank(address(governance));
        record.setGovernanceContracts(laterVote, laterFaults);
        vm.expectRevert(GovernanceRecord.GovernanceContractsRecorded.selector);
        vm.prank(address(governance));
        record.setGovernanceContracts(votes, faults);
        assertEq(address(record.vote()), address(votes));
        assertEq(address(record.faultProof()), address(faults));
    }

    function test_OnlyTheTimelockRecords() public {
        address[4] memory callers = [stranger, multisig, address(registry), address(schedule)];
        for (uint256 i = 0; i < callers.length; ++i) {
            vm.expectRevert(GovernanceRecord.UnauthorizedGovernance.selector);
            vm.prank(callers[i]);
            record.setGovernanceContracts(votes, faults);
        }
        assertEq(address(record.vote()), address(0));
    }

    function test_AVoteContractOverAnotherScheduleIsRefused() public {
        // Another schedule over the same registry and vault, which the registry does not name.
        ParameterVote elsewhere = new ParameterVote(_newSchedule(), NORMAL, FAST);
        vm.expectRevert(GovernanceRecord.InvalidGovernanceContracts.selector);
        vm.prank(address(governance));
        record.setGovernanceContracts(elsewhere, faults);
        assertEq(address(record.vote()), address(0));
    }

    function test_AFaultProofContractOverAnotherVaultIsRefused() public {
        Vault other = Vaults.deploy(
            new MockUSDC(),
            vault.checkpointSigner(),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            7 days,
            3 days,
            1 days,
            checkpointTerms(),
            new address[](0)
        );
        FaultProof elsewhere = new FaultProof(other, BOND_BURN_BPS);
        vm.expectRevert(GovernanceRecord.InvalidGovernanceContracts.selector);
        vm.prank(address(governance));
        record.setGovernanceContracts(votes, elsewhere);
        assertEq(address(record.faultProof()), address(0));
    }

    function test_AnAddressWithNoCodeIsRefused() public {
        vm.expectRevert();
        vm.prank(address(governance));
        record.setGovernanceContracts(ParameterVote(stranger), faults);
        vm.expectRevert();
        vm.prank(address(governance));
        record.setGovernanceContracts(votes, FaultProof(stranger));
        assertEq(address(record.vote()), address(0));
    }

    /// A schedule built by a test fixture names a record of its own, not its predecessor's.
    function test_EachScheduleCreatesItsOwnRecord() public {
        OperatorSchedule another = _newSchedule();
        assertTrue(address(another.governanceRecord()) != address(record));
        assertEq(address(another.governanceRecord().schedule()), address(another));
    }
}

/// A vote contract that has passed a proposal, or a fault proof contract that has proven a fault, is refused: no
/// contract an input proof reads through the record comes with events from before its recording.
contract GovernanceRecordInputsTest is LivenessTest {
    GovernanceRecord internal record;
    ParameterVote internal votes;
    FaultProof internal faults;

    function setUp() public {
        _deployLiveness();
        _startTurn();
        // Alice takes the turn: her first head binds her assignment under the vault's first epoch.
        _beat();
        record = schedule.governanceRecord();
        votes = new ParameterVote(schedule, 10 days, 1 hours);
        faults = new FaultProof(vault, BOND_BURN_BPS);
    }

    function test_AVoteThatHasPassedAProposalIsRefused() public {
        vm.prank(alice);
        uint256 id = votes.propose(bytes('{"ClearNotice":null}'), false);
        vm.prank(bob);
        votes.vote(id);
        assertEq(votes.inputCount(), 1);
        _expectRefused(votes, faults);
        _record(new ParameterVote(schedule, 10 days, 1 hours), faults);
    }

    function test_AFaultProofThatHasProvenAFaultIsRefused() public {
        LogHeads.HeadV2 memory a = _nextHead();
        LogHeads.HeadV2 memory b = _nextHead();
        b.link = keccak256(abi.encode("rolled back", a.seq));
        b.signedAt = a.signedAt + 1;
        faults.prove(
            vault.signerEpoch(),
            FaultProof.Evidence(a, _sign(a, _signerKey()), UNCHECKED_PQ, 0),
            FaultProof.Evidence(b, _sign(b, _signerKey()), UNCHECKED_PQ, 0)
        );
        assertEq(faults.inputCount(), 1);
        _expectRefused(votes, faults);
        _record(votes, new FaultProof(vault, BOND_BURN_BPS));
    }

    /// A proposal that has not passed and a vote cast count nothing, so the contracts are recorded.
    function test_ContractsThatHaveCountedNothingAreRecorded() public {
        vm.prank(alice);
        votes.propose(bytes('{"ClearNotice":null}'), false);
        assertEq(votes.inputCount(), 0);
        _record(votes, faults);
    }

    function _expectRefused(ParameterVote vote_, FaultProof faultProof_) internal {
        vm.expectRevert(GovernanceRecord.GovernanceContractsHaveInputs.selector);
        vm.prank(address(governance));
        record.setGovernanceContracts(vote_, faultProof_);
        assertEq(address(record.vote()), address(0));
    }

    function _record(ParameterVote vote_, FaultProof faultProof_) internal {
        vm.prank(address(governance));
        record.setGovernanceContracts(vote_, faultProof_);
        assertEq(address(record.vote()), address(vote_));
        assertEq(address(record.faultProof()), address(faultProof_));
    }
}
