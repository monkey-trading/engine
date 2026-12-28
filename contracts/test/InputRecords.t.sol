// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Vm} from "forge-std/Test.sol";

import {InputRecords} from "../src/InputRecords.sol";
import {OperatorRegistry} from "../src/OperatorRegistry.sol";
import {Staking} from "../src/Staking.sol";
import {InputRecordsHarness} from "./mocks/InputRecordsHarness.sol";
import {MockArbSys} from "./mocks/MockArbSys.sol";
import {SlashingTest} from "./helpers/SlashingTest.sol";

/// The count, running hash and times of the events the engine mirrors, against the vectors the engine shares
/// (`crates/core/tests/fixtures/input_records.json`) and against each event `Staking` and the registry emit.
contract InputRecordsTest is SlashingTest {
    address private constant A = address(0xa11c);
    address private constant B = address(0x0b0b);
    address private constant SLASHER = address(0x5a5a);
    address private constant RECIPIENT = address(0xeeee);

    string private fixture;
    bytes32 private expectedHash;
    uint256 private expectedCount;

    function setUp() public {
        fixture = vm.readFile(string.concat(vm.projectRoot(), "/../crates/core/tests/fixtures/input_records.json"));
        _deploySlashing();
    }

    /// Each vector's record is its kind, block, time and fields as the definition joins them, and the harness's
    /// chain over them reaches each vector's hash, for every contract's chain: the vault's, whose invented surplus is
    /// below the least the vault books, only so.
    function test_EveryVectorChainsAsTheDefinitionSays() public {
        string[6] memory contracts = ["staking", "registry", "schedule", "vote", "fault_proof", "vault"];
        assertEq(_count(".chains"), contracts.length);
        for (uint256 c = 0; c < contracts.length; ++c) {
            string memory chain = string.concat(".chains[", vm.toString(c), "]");
            assertEq(vm.parseJsonString(fixture, string.concat(chain, ".contract")), contracts[c]);
            InputRecordsHarness harness = new InputRecordsHarness();
            uint256 count = _count(string.concat(chain, ".records"));
            assertGe(count, 4);
            for (uint256 i = 0; i < count; ++i) {
                string memory entry = string.concat(chain, ".records[", vm.toString(i), "]");
                bytes32 kind = vm.parseJsonBytes32(fixture, string.concat(entry, ".kind"));
                uint256 blockNumber = vm.parseJsonUint(fixture, string.concat(entry, ".block"));
                uint256 time = vm.parseJsonUint(fixture, string.concat(entry, ".time"));
                bytes memory fields = vm.parseJsonBytes(fixture, string.concat(entry, ".fields"));
                bytes memory record = vm.parseJsonBytes(fixture, string.concat(entry, ".record"));
                assertEq(kind, keccak256(bytes(vm.parseJsonString(fixture, string.concat(entry, ".event")))), entry);
                assertEq(record, abi.encodePacked(kind, blockNumber, time, fields), entry);
                assertEq(keccak256(record), vm.parseJsonBytes32(fixture, string.concat(entry, ".record_hash")), entry);
                vm.roll(blockNumber);
                vm.warp(time);
                harness.record(kind, fields);
                assertEq(harness.inputCount(), i + 1, entry);
                assertEq(harness.inputHashAt(i + 1), vm.parseJsonBytes32(fixture, string.concat(entry, ".hash")), entry);
                assertEq(harness.inputTimeAt(i + 1), time, entry);
            }
        }
    }

    /// `Staking`, taking the actions behind the staking vectors at their blocks and times, reaches each hash.
    function test_StakingEmitsTheStakingVectors() public {
        standIn.name(SLASHER, true);
        _at(1_000_001, 1_800_000_000);
        _stake(A, 1_000e18);
        _expectVector(0);
        _at(1_000_002, 1_800_000_012);
        _stake(B, 400e18);
        _expectVector(1);
        _at(1_000_003, 1_800_000_024);
        _startUnstake(B, 150e18);
        _at(1_000_010, 1_800_000_100);
        vm.startPrank(SLASHER);
        staking.reserve(A, 250e18);
        staking.slash(A, 250e18, RECIPIENT);
        vm.stopPrank();
        _expectVector(2);
        _at(1_000_020, 1_800_864_072);
        vm.prank(B);
        staking.completeUnstake();
        _expectVector(3);
        _at(1_000_021, 1_800_864_090);
        _startUnstake(B, 100e18);
        _at(1_000_022, 1_800_864_100);
        vm.startPrank(SLASHER);
        assertEq(staking.reserve(B, 300e18), 250e18);
        staking.slash(B, 120e18, RECIPIENT);
        vm.stopPrank();
        _expectVector(4);
        assertEq(staking.inputCount(), 5);
    }

    /// Every `Staked`, `UnstakeCompleted` and `Slashed` is recorded from its own log, and nothing else is.
    function test_StakingRecordsEachMirroredEventFromItsLog() public {
        bytes32[] memory kinds = new bytes32[](3);
        (kinds[0], kinds[1], kinds[2]) =
        (Staking.Staked.selector, Staking.UnstakeCompleted.selector, Staking.Slashed.selector);
        address staker = makeAddr("staker");
        address candidate = makeAddr("candidate");
        _candidate(candidate, MIN_BOND, 1);
        expectedCount = staking.inputCount();
        expectedHash = staking.inputHashAt(expectedCount);
        vm.recordLogs();
        _stake(staker, 1_000e18);
        _fold(address(staking), kinds);
        vm.roll(block.number + 1);
        vm.prank(staker);
        staking.delegate(candidate, 600e18);
        _startUnstake(staker, 700e18);
        votes.reserve(staker, 500e18);
        _fold(address(staking), kinds);
        vm.roll(block.number + 1);
        votes.slash(staker, 300e18, recipient);
        _fold(address(staking), kinds);
        vm.warp(block.timestamp + COOLDOWN);
        vm.roll(block.number + 1);
        vm.prank(staker);
        staking.completeUnstake();
        _fold(address(staking), kinds);
        vm.roll(block.number + 1);
        faults.slashBond(candidate, type(uint256).max, recipient);
        _fold(address(staking), kinds);
        assertEq(expectedCount, 5);
        _expectChain(staking);
        assertEq(staking.inputTimeAt(expectedCount), block.timestamp);
    }

    /// Every `RotationChanged`, `Elected` and `OperatorInstalled` the registry emits is recorded from its own
    /// log, and nothing else is.
    function test_TheRegistryRecordsEachMirroredEventFromItsLog() public {
        bytes32[] memory kinds = new bytes32[](3);
        (kinds[0], kinds[1], kinds[2]) =
        (
            OperatorRegistry.RotationChanged.selector,
            OperatorRegistry.Elected.selector,
            OperatorRegistry.OperatorInstalled.selector
        );
        address candidate = makeAddr("candidate");
        vm.recordLogs();
        _candidate(candidate, MIN_BOND, 1);
        _delegate(candidate, candidate);
        _fold(address(registry), kinds);
        _setRotation(true);
        _fold(address(registry), kinds);
        vm.roll(block.number + 1);
        _closeNext();
        _fold(address(registry), kinds);
        assertEq(registry.pendingElection().candidate, candidate);
        _setRotation(false);
        _fold(address(registry), kinds);
        _govern(
            address(registry),
            abi.encodeCall(
                OperatorRegistry.installOperator,
                (candidate, _key(candidate), _pqKeyId(_key(candidate)), _digest(1), CONFIG)
            )
        );
        _fold(address(registry), kinds);
        assertEq(expectedCount, 4);
        _expectChain(registry);
    }

    /// The block a record and a history entry name is Arbitrum's L2 block where `ArbSys` answers.
    function test_TheBlockIsArbitrumsL2BlockWhereArbSysAnswers() public {
        MockArbSys arbSys = new MockArbSys();
        vm.etch(address(0x64), address(arbSys).code);
        MockArbSys(address(0x64)).setBlockNumber(500_000_000);
        vm.roll(20_000_000);
        InputRecordsHarness harness = new InputRecordsHarness();
        harness.record(bytes32(uint256(1)), "");
        assertEq(
            harness.inputHashAt(1),
            keccak256(
                abi.encodePacked(
                    bytes32(0), keccak256(abi.encodePacked(bytes32(uint256(1)), uint256(500_000_000), block.timestamp))
                )
            )
        );
        _stake(A, 7);
        MockArbSys(address(0x64)).setBlockNumber(500_000_001);
        assertEq(staking.stakeAt(A, 500_000_000), 7);
        assertEq(staking.stakeAt(A, 499_999_999), 0);
    }

    function test_ReadsPastTheCountRevert() public {
        assertEq(staking.inputCount(), 0);
        assertEq(staking.inputHashAt(0), bytes32(0));
        vm.expectRevert(abi.encodeWithSelector(InputRecords.NoInput.selector, 1));
        staking.inputHashAt(1);
        vm.expectRevert(abi.encodeWithSelector(InputRecords.NoInput.selector, 0));
        staking.inputTimeAt(0);
        _stake(A, 1);
        assertEq(staking.inputTimeAt(1), block.timestamp);
        vm.expectRevert(abi.encodeWithSelector(InputRecords.NoInput.selector, 2));
        registry.inputTimeAt(2);
    }

    function _count(string memory key) private view returns (uint256 count) {
        while (vm.keyExistsJson(fixture, string.concat(key, "[", vm.toString(count), "]"))) ++count;
    }

    function _at(uint256 blockNumber, uint256 time) private {
        vm.roll(blockNumber);
        vm.warp(time);
    }

    function _expectVector(uint256 i) private view {
        string memory entry = string.concat(".chains[0].records[", vm.toString(i), "]");
        assertEq(staking.inputCount(), i + 1, entry);
        assertEq(staking.inputHashAt(i + 1), vm.parseJsonBytes32(fixture, string.concat(entry, ".hash")), entry);
        assertEq(staking.inputTimeAt(i + 1), vm.parseJsonUint(fixture, string.concat(entry, ".time")), entry);
    }

    /// @dev Extends the expected chain with the recorded logs of `emitter` whose topic0 is one of `kinds`, each
    /// at the current block and time: its fields are its indexed topics then its data, as every mirrored event
    /// declares its indexed fields first.
    function _fold(address emitter, bytes32[] memory kinds) private {
        Vm.Log[] memory logs = vm.getRecordedLogs();
        for (uint256 i = 0; i < logs.length; ++i) {
            if (logs[i].emitter != emitter || !_mirrored(logs[i].topics[0], kinds)) continue;
            bytes memory fields;
            for (uint256 t = 1; t < logs[i].topics.length; ++t) {
                fields = bytes.concat(fields, logs[i].topics[t]);
            }
            fields = bytes.concat(fields, logs[i].data);
            bytes32 record = keccak256(abi.encodePacked(logs[i].topics[0], block.number, block.timestamp, fields));
            expectedHash = keccak256(abi.encodePacked(expectedHash, record));
            ++expectedCount;
        }
        vm.recordLogs();
    }

    function _mirrored(bytes32 topic, bytes32[] memory kinds) private pure returns (bool) {
        for (uint256 k = 0; k < kinds.length; ++k) {
            if (kinds[k] == topic) return true;
        }
        return false;
    }

    function _expectChain(InputRecords records) private view {
        assertEq(records.inputCount(), expectedCount);
        assertEq(records.inputHashAt(expectedCount), expectedHash);
    }
}
