// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Vm} from "forge-std/Test.sol";

import {FaultProof} from "../src/FaultProof.sol";
import {InputRecords} from "../src/InputRecords.sol";
import {LogHeads} from "../src/LogHeads.sol";
import {OperatorSchedule} from "../src/OperatorSchedule.sol";
import {ParameterVote} from "../src/ParameterVote.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";

/// The counts, running hashes and times of the events the engine mirrors from the schedule (`RotationSetAdopted`,
/// `TurnAssigned`), the parameter vote (`ProposalPassed`) and the fault proof contract (`FaultProven`): each contract,
/// taking the actions behind its vectors (`crates/core/tests/fixtures/input_records.json`) at their blocks and times,
/// reaches each vector's hash, and records every such event from its own log, each with its fields as the log carries
/// them, at the block and time it was emitted, and nothing else.
contract InputRecordsGovernanceTest is LivenessTest {
    /// @dev The vector chains' places in the fixture.
    uint256 private constant SCHEDULE_CHAIN = 2;
    uint256 private constant VOTE_CHAIN = 3;
    uint256 private constant FAULT_PROOF_CHAIN = 4;

    string private fixture;
    FaultProof internal faults;
    ParameterVote internal vote;

    /// @dev Each emitter's chain as folded from its logs.
    mapping(address emitter => uint256) private foldedCount;
    mapping(address emitter => bytes32) private foldedHash;

    function setUp() public {
        fixture = vm.readFile(string.concat(vm.projectRoot(), "/../crates/core/tests/fixtures/input_records.json"));
        _deployLiveness();
        faults = new FaultProof(vault, BOND_BURN_BPS);
        vm.recordLogs();
    }

    /// Two turns of four members: a set adopted, each turn drawn for alice and promoted past her, four proposals
    /// passed, of every command length the encoding pads differently, and the four assignments' faults proven.
    function test_TheScheduleVoteAndFaultProofEmitTheirVectors() public {
        ARB.setBlockNumber(100_000_101);
        _adopt();
        _expectVector(SCHEDULE_CHAIN, schedule);
        turn = _nextTurn() + 1;
        address[] memory order = new address[](1);
        order[0] = alice;
        seed = _relayOrder(turn, order);
        _relayPicking(turn + 1, setId, alice);
        ARB.setBlockNumber(100_000_102);
        _draw(turn);
        _fold();
        _expectVector(SCHEDULE_CHAIN, schedule);
        vm.warp(schedule.boundary(turn));
        _beat();
        vote = new ParameterVote(schedule, 3 days, 1 hours);
        // 54 bytes, then 20, 32 and 100: a part word, a whole one and several.
        _pass(100_000_103, 3, bytes('{"SetNotice":{"text":"Trading resumes at 14:30 UTC."}}'), false);
        _expectVector(VOTE_CHAIN, vote);
        _prove(100_000_104, 5);
        _expectVector(FAULT_PROOF_CHAIN, faults);
        _lapse();
        ARB.setBlockNumber(100_000_105);
        schedule.promote();
        _fold();
        _expectVector(SCHEDULE_CHAIN, schedule);
        _beat();
        _pass(100_000_106, 2, bytes('{"ClearNotice":null}'), true);
        _expectVector(VOTE_CHAIN, vote);
        _prove(100_000_107, 4);
        _expectVector(FAULT_PROOF_CHAIN, faults);
        ARB.setBlockNumber(100_000_108);
        _draw(turn + 1);
        _fold();
        _expectVector(SCHEDULE_CHAIN, schedule);
        vm.warp(schedule.boundary(turn + 1));
        _beat();
        _pass(100_000_109, 7, bytes('{"SetStressFloor": {"level": 2}}'), false);
        _expectVector(VOTE_CHAIN, vote);
        _prove(100_000_110, 3);
        _expectVector(FAULT_PROOF_CHAIN, faults);
        _lapse();
        ARB.setBlockNumber(100_000_111);
        schedule.promote();
        _fold();
        _expectVector(SCHEDULE_CHAIN, schedule);
        _beat();
        _pass(
            100_000_112,
            6,
            bytes(
                '{"SetParams":{"close_out_level_bps":5000,"profit_fee_bps":1000,"stress_floor":0,"note":"quarterly"}}'
            ),
            false
        );
        _expectVector(VOTE_CHAIN, vote);
        _prove(100_000_113, 9);
        _expectVector(FAULT_PROOF_CHAIN, faults);
        assertEq(schedule.inputCount(), _count(SCHEDULE_CHAIN));
        assertEq(vote.inputCount(), _count(VOTE_CHAIN));
        assertEq(faults.inputCount(), _count(FAULT_PROOF_CHAIN));
    }

    /// A skip's assignment and a later close's adoption are recorded too, and a proposal that does not pass, a witness
    /// and a standby registration record nothing.
    function test_TheScheduleRecordsASkipAndEveryAdoption() public {
        _adopt();
        turn = _nextTurn() + 1;
        address[] memory order = new address[](2);
        (order[0], order[1]) = (alice, bob);
        seed = _relayOrder(turn, order);
        _draw(turn);
        _fold();
        vm.warp(schedule.boundary(turn));
        (uint16 slots,,) = schedule.takeWindow();
        _nextSlot(10, 240);
        _witnessFromNow(slots);
        _nextSlot(5, 240);
        schedule.skip();
        _fold();
        assertEq(schedule.turnOf(turn).reason, 1, "a skip");
        _registerStandby(carol);
        vote = new ParameterVote(schedule, 3 days, 1 hours);
        vm.prank(alice);
        vote.propose(bytes('{"ClearNotice":null}'), false);
        _fold();
        assertEq(vote.inputCount(), 0, "no proposal passed");
        ARB.setBlockNumber(ARB.arbBlockNumber() + 1);
        _closeNext();
        _fold();
        assertEq(schedule.setCount(), 2);
        _expectFolded(schedule);
        assertEq(schedule.inputCount(), 4);
        assertEq(schedule.inputTimeAt(4), block.timestamp);
    }

    /// @dev Registers alice, bob, carol and dave with stakes 4:3:2:1, turns rotation on and closes, as `_rotate` does,
    /// folding the close's logs before it warps to when the set takes effect.
    function _adopt() internal {
        address[] memory members = new address[](4);
        uint256[] memory stakes = new uint256[](4);
        (members[0], members[1], members[2], members[3]) = (alice, bob, carol, dave);
        (stakes[0], stakes[1], stakes[2], stakes[3]) = (40_000e18, 30_000e18, 20_000e18, 10_000e18);
        for (uint256 i = 0; i < members.length; ++i) {
            _candidate(members[i], stakes[i], i + 1);
            _delegate(members[i], members[i]);
        }
        _setRotation(true);
        _closeNext();
        _fold();
        setId = schedule.pendingSetId();
        (, uint64 effectiveAt,,) = schedule.setOf(setId);
        vm.warp(effectiveAt);
    }

    /// @dev Alice proposes `command` and bob passes it in Arbitrum block `blockNumber`, `later` seconds on.
    function _pass(uint256 blockNumber, uint256 later, bytes memory command, bool fast) internal {
        vm.prank(alice);
        uint256 id = vote.propose(command, fast);
        ARB.setBlockNumber(blockNumber);
        vm.warp(block.timestamp + later);
        vm.prank(bob);
        vote.vote(id);
        _fold();
    }

    /// @dev Proves the turn in effect's current assignment faulty, `later` seconds on, in Arbitrum block
    /// `blockNumber`: two heads at its next seq with different links, both signed by the epoch's key.
    function _prove(uint256 blockNumber, uint256 later) internal {
        vm.warp(block.timestamp + later);
        LogHeads.HeadV2 memory a = _nextHead();
        LogHeads.HeadV2 memory b = _nextHead();
        b.link = keccak256(abi.encode("rolled back", a.seq));
        b.signedAt = a.signedAt + 1;
        ARB.setBlockNumber(blockNumber);
        uint64 epoch = vault.signerEpoch();
        faults.prove(
            epoch,
            FaultProof.Evidence(a, _sign(a, _signerKey()), UNCHECKED_PQ, _latestRevision(a)),
            FaultProof.Evidence(b, _sign(b, _signerKey()), UNCHECKED_PQ, _latestRevision(b))
        );
        _fold();
    }

    function _latestRevision(LogHeads.HeadV2 memory head) internal view returns (uint256) {
        (, uint256 count,) = schedule.assignmentHeadOf(head.turn, head.position);
        return count - 1;
    }

    /// @dev Asserts that `records`, as its logs fold, has just reached the next vector of chain `chain`: its count,
    /// hash, time and block.
    function _expectVector(uint256 chain, InputRecords records) internal view {
        _expectFolded(records);
        uint256 n = records.inputCount();
        string memory entry = string.concat(".chains[", vm.toString(chain), "].records[", vm.toString(n - 1), "]");
        assertEq(records.inputHashAt(n), vm.parseJsonBytes32(fixture, string.concat(entry, ".hash")), entry);
        assertEq(records.inputTimeAt(n), vm.parseJsonUint(fixture, string.concat(entry, ".time")), entry);
        assertEq(ARB.arbBlockNumber(), vm.parseJsonUint(fixture, string.concat(entry, ".block")), entry);
    }

    /// @dev Asserts that `records`'s chain is the one its logs fold to.
    function _expectFolded(InputRecords records) internal view {
        assertEq(records.inputCount(), foldedCount[address(records)], "nothing but the mirrored events");
        assertEq(records.inputHashAt(foldedCount[address(records)]), foldedHash[address(records)]);
    }

    function _count(uint256 chain) internal view returns (uint256 count) {
        string memory key = string.concat(".chains[", vm.toString(chain), "].records");
        while (vm.keyExistsJson(fixture, string.concat(key, "[", vm.toString(count), "]"))) ++count;
    }

    /// @dev Extends each emitter's expected chain with its recorded logs of the events the engine mirrors, each at the
    /// current Arbitrum block and time, its fields rebuilt from its topics and data in their declared order.
    function _fold() internal {
        Vm.Log[] memory logs = vm.getRecordedLogs();
        for (uint256 i = 0; i < logs.length; ++i) {
            bytes32 kind = logs[i].topics[0];
            bytes memory fields;
            if (kind == OperatorSchedule.RotationSetAdopted.selector) {
                fields = _adoptionFields(logs[i]);
            } else if (kind == ParameterVote.ProposalPassed.selector) {
                (bool fast, uint256 yesWeight, uint256 totalWeight, bytes32 commandHash, bytes memory command) =
                    abi.decode(logs[i].data, (bool, uint256, uint256, bytes32, bytes));
                fields = abi.encode(
                    uint256(logs[i].topics[1]),
                    uint32(uint256(logs[i].topics[2])),
                    fast,
                    yesWeight,
                    totalWeight,
                    commandHash,
                    command
                );
            } else if (kind == OperatorSchedule.TurnAssigned.selector || kind == FaultProof.FaultProven.selector) {
                // Every field static and the indexed ones declared first: the topics, then the data.
                fields = bytes.concat(logs[i].topics[1], logs[i].topics[2], logs[i].data);
            } else {
                continue;
            }
            address emitter = logs[i].emitter;
            bytes32 record = keccak256(abi.encodePacked(kind, ARB.arbBlockNumber(), block.timestamp, fields));
            foldedHash[emitter] = keccak256(abi.encodePacked(foldedHash[emitter], record));
            ++foldedCount[emitter];
        }
        vm.recordLogs();
    }

    /// @dev `abi.encode` of a `RotationSetAdopted` log's fields in their declared order.
    function _adoptionFields(Vm.Log memory log) internal pure returns (bytes memory) {
        (
            uint64 effectiveAt,
            bool quorum,
            address[] memory candidates,
            address[] memory adminKeys,
            bytes32[] memory adminPqKeyIds,
            uint256[] memory weights
        ) = abi.decode(log.data, (uint64, bool, address[], address[], bytes32[], uint256[]));
        return abi.encode(
            uint32(uint256(log.topics[1])),
            uint64(uint256(log.topics[2])),
            effectiveAt,
            quorum,
            candidates,
            adminKeys,
            adminPqKeyIds,
            weights
        );
    }
}
