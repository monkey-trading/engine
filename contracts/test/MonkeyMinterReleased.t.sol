// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {MonkeyMinter} from "../src/MonkeyMinter.sol";
import {MonkeyToken} from "../src/MonkeyToken.sol";
import {Vault} from "../src/Vault.sol";
import {GovernanceTest} from "./helpers/GovernanceTest.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {
    MAX_INTERVAL,
    NO_HOLDS,
    STAMP_TOLERANCE,
    YOUNG_CAP_BPS,
    YOUNG_FOR,
    postNextCheckpoint
} from "./helpers/CheckpointSigning.sol";
import {Vaults} from "./helpers/Vaults.sol";

/// The minter mints no more, in total, than the engine's schedule has released by the block's time.
/// `crates/core/tests/fixtures/emissions_released.json` holds what the engine finalised by a command
/// at each of its times; `emissions_released.rs` checks it on the engine's side.
contract MonkeyMinterReleasedTest is GovernanceTest {
    uint256 private constant KEY = 0x1234;
    uint256 private constant BUDGET = 1e23;
    uint256 private constant PERIOD = 600;
    /// The least challenge window, so a claim follows its checkpoint well within one of the schedule's periods.
    uint64 private constant WINDOW = 1;
    uint256 private constant ERA = 26_280 * PERIOD;
    uint8 private constant ENTITLEMENT_LEAF = 8;

    string private fixture;
    uint256 private start;
    Vault private vault;
    MonkeyMinter private minter;
    MonkeyToken private monkey;
    uint64 private seq;

    function setUp() public {
        vm.warp(1_800_000_000);
        governance = _deployGovernance();
        vault = _vault(KEY);
        // The schedule starts once the timelock has named the vault, as a deployment's starts after it.
        start = vm.getBlockTimestamp() + GOVERNANCE_DELAY;
        minter = new MonkeyMinter(governance, BUDGET, start);
        monkey = minter.monkey();
        _govern(address(minter), abi.encodeCall(MonkeyMinter.setVault, (vault)));
        assertEq(vm.getBlockTimestamp(), start);
        fixture = vm.readFile(string.concat(vm.projectRoot(), "/../crates/core/tests/fixtures/emissions_released.json"));
    }

    function testTheScheduleConstantsAreTheEngines() public view {
        assertEq(minter.PERIOD_SECONDS(), vm.parseJsonUint(fixture, ".period_seconds"));
        assertEq(minter.PERIODS_PER_HALVING(), vm.parseJsonUint(fixture, ".periods_per_halving"));
        assertEq(minter.MAX_PERIOD_BUDGET(), vm.parseJsonUint(fixture, ".max_period_budget"));
        assertEq(minter.MAX_EMISSIONS_START(), vm.parseJsonUint(fixture, ".last_second"));
        assertEq(minter.periodBudget(), BUDGET);
        assertEq(minter.emissionsStart(), start);
    }

    function testReleasedIsWhatTheEngineFinalisedAtEveryVectorsTime() public {
        uint256 schedules = _count(".schedules");
        assertGe(schedules, 4);
        for (uint256 i; i < schedules; ++i) {
            string memory schedule = string.concat(".schedules[", vm.toString(i), "]");
            uint256 budget = vm.parseJsonUint(fixture, string.concat(schedule, ".period_budget"));
            uint256 scheduleStart = vm.parseJsonUint(fixture, string.concat(schedule, ".start"));
            MonkeyMinter scheduled = new MonkeyMinter(governance, budget, scheduleStart);
            uint256 readings = _count(string.concat(schedule, ".released"));
            assertGe(readings, 4);
            for (uint256 j; j < readings; ++j) {
                string memory reading = string.concat(schedule, ".released[", vm.toString(j), "]");
                uint256 time = vm.parseJsonUint(fixture, string.concat(reading, ".at"));
                assertEq(
                    scheduled.released(time), vm.parseJsonUint(fixture, string.concat(reading, ".released")), reading
                );
            }
        }
    }

    function testNothingIsReleasedOrMintedBeforeThePeriodZeroEnds() public {
        assertEq(minter.released(0), 0);
        assertEq(minter.released(start - 1), 0);
        assertEq(minter.released(start + PERIOD - 1), 0);
        assertEq(minter.released(start + PERIOD), BUDGET);
        address alice = makeAddr("alice");
        _post(_leaf(alice, 1));
        vm.warp(start + PERIOD - 1);
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.PastReleased.selector, 1, 0, 0));
        minter.claimEmissions(alice, 1, seq, new bytes32[](0));
        vm.warp(start + PERIOD);
        assertEq(minter.claimEmissions(alice, 1, seq, new bytes32[](0)), 1);
    }

    /// A root proving more than is released, as a false one could, mints nothing until the periods
    /// that release it end, and the bound is on the total across accounts.
    function testAClaimPastTheReleasedWaitsForItsPeriodsAcrossAccounts() public {
        address alice = makeAddr("alice");
        address bob = makeAddr("bob");
        vm.warp(start + 3 * PERIOD);
        _post(_leaf(alice, 3 * BUDGET + 1));
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.PastReleased.selector, 3 * BUDGET + 1, 0, 3 * BUDGET));
        minter.claimEmissions(alice, 3 * BUDGET + 1, seq, new bytes32[](0));
        assertEq(minter.emissionsClaimed(alice), 0, "a refused claim moves no record");
        vm.warp(start + 4 * PERIOD - 1);
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.PastReleased.selector, 3 * BUDGET + 1, 0, 3 * BUDGET));
        minter.claimEmissions(alice, 3 * BUDGET + 1, seq, new bytes32[](0));
        vm.warp(start + 4 * PERIOD);
        assertEq(minter.claimEmissions(alice, 3 * BUDGET + 1, seq, new bytes32[](0)), 3 * BUDGET + 1);

        _post(_leaf(bob, BUDGET));
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.PastReleased.selector, BUDGET, 3 * BUDGET + 1, 4 * BUDGET));
        minter.claimEmissions(bob, BUDGET, seq, new bytes32[](0));
        vm.warp(start + 5 * PERIOD);
        assertEq(minter.claimEmissions(bob, BUDGET, seq, new bytes32[](0)), BUDGET);
        assertEq(minter.totalClaimed(), 4 * BUDGET + 1);
        assertEq(monkey.totalSupply(), 4 * BUDGET + 1);
    }

    /// A burn lowers the total supply but not the total the minter has minted. The minter therefore mints no more than
    /// the schedule has released, whatever room a burn frees under the cap.
    function testABurnLetsTheMinterMintNoMoreThanIsReleased() public {
        address alice = makeAddr("alice");
        address bob = makeAddr("bob");
        vm.warp(start + 2 * PERIOD);
        _post(_leaf(alice, 2 * BUDGET));
        minter.claimEmissions(alice, 2 * BUDGET, seq, new bytes32[](0));
        vm.prank(alice);
        monkey.burn(BUDGET);
        assertEq(monkey.totalSupply(), BUDGET, "the burn lowers the supply");
        assertEq(minter.totalClaimed(), 2 * BUDGET, "and leaves the minter's total");
        _post(_leaf(bob, 1));
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.PastReleased.selector, 1, 2 * BUDGET, 2 * BUDGET));
        minter.claimEmissions(bob, 1, seq, new bytes32[](0));
        vm.warp(start + 3 * PERIOD);
        assertEq(minter.claimEmissions(bob, 1, seq, new bytes32[](0)), 1, "until the next period releases more");
    }

    function testTheBoundHalvesAtEachHalving() public {
        address alice = makeAddr("alice");
        uint256 era = 26_280 * BUDGET;
        assertEq(minter.released(start + ERA - 1), era - BUDGET);
        assertEq(minter.released(start + ERA), era);
        assertEq(minter.released(start + ERA + PERIOD), era + BUDGET / 2);
        assertEq(minter.released(start + 2 * ERA + PERIOD), era + era / 2 + BUDGET / 4);
        _post(_leaf(alice, era + 1));
        vm.warp(start + ERA);
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.PastReleased.selector, era + 1, 0, era));
        minter.claimEmissions(alice, era + 1, seq, new bytes32[](0));
        vm.warp(start + ERA + PERIOD);
        assertEq(minter.claimEmissions(alice, era + 1, seq, new bytes32[](0)), era + 1);
    }

    function testFuzzAClaimPaysUpToTheReleasedAndNoFurther(uint256 elapsed, uint256 extra) public {
        address alice = makeAddr("alice");
        // At a period's start, so the two checkpoints' windows end within the period.
        vm.warp(start + bound(elapsed, 0, 80 * ERA) / PERIOD * PERIOD);
        uint256 released = minter.released(vm.getBlockTimestamp());
        extra = bound(extra, 1, monkey.cap());
        _post(_leaf(alice, released + extra));
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.PastReleased.selector, released + extra, 0, released));
        minter.claimEmissions(alice, released + extra, seq, new bytes32[](0));
        vm.assume(released != 0);
        _post(_leaf(alice, released));
        assertEq(minter.claimEmissions(alice, released, seq, new bytes32[](0)), released);
        assertEq(minter.totalClaimed(), released);
        assertEq(monkey.totalSupply(), released);
    }

    /// The minter's total spans every vault it followed, so a move to a launch vault, whose carried log
    /// entitles each account afresh, counts what the vault before it minted.
    function testAMoveKeepsTheTotalMinted() public {
        address alice = makeAddr("alice");
        address bob = makeAddr("bob");
        vm.warp(start + 10 * PERIOD);
        _post(_leaf(alice, 6 * BUDGET));
        minter.claimEmissions(alice, 6 * BUDGET, seq, new bytes32[](0));

        Vault launch = _vault(KEY + 1);
        vm.prank(multisig);
        vault.retireSigner();
        _govern(address(minter), abi.encodeCall(MonkeyMinter.setVault, (launch)));
        uint256 released = minter.released(vm.getBlockTimestamp());
        uint256 room = released - 6 * BUDGET;
        _sign(launch, KEY + 1, 1, _leaf(bob, room + 1));
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.PastReleased.selector, room + 1, 6 * BUDGET, released));
        minter.claimEmissions(bob, room + 1, 1, new bytes32[](0));
        _sign(launch, KEY + 1, 2, _leaf(bob, room));
        assertEq(minter.claimEmissions(bob, room, 2, new bytes32[](0)), room);
        assertEq(minter.totalClaimed(), released);
        assertEq(monkey.totalSupply(), released);
    }

    function testRefusesAStartPastTheEnginesLastStamp() public {
        uint256 last = minter.MAX_EMISSIONS_START();
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.InvalidEmissionsStart.selector, last + 1));
        new MonkeyMinter(governance, BUDGET, last + 1);
    }

    function testAcceptsAStartAtTheEnginesLastStamp() public {
        uint256 last = minter.MAX_EMISSIONS_START();
        MonkeyMinter latest = new MonkeyMinter(governance, BUDGET, last);
        assertEq(latest.released(last + PERIOD - 1), 0);
        assertEq(latest.released(last + PERIOD), BUDGET);
    }

    function testFuzzReleasedIsEveryEndedPeriodsBudget(uint256 budget, uint256 scheduleStart, uint256 time) public {
        budget = bound(budget, 1, minter.MAX_PERIOD_BUDGET());
        scheduleStart = bound(scheduleStart, 0, minter.MAX_EMISSIONS_START());
        MonkeyMinter scheduled = new MonkeyMinter(governance, budget, scheduleStart);
        uint256 released = scheduled.released(time);
        assertEq(released, _sumOfEndedBudgets(budget, time < scheduleStart ? 0 : (time - scheduleStart) / PERIOD));
        assertLt(released, scheduled.monkey().cap());
        if (time != 0) assertLe(scheduled.released(time - 1), released);
    }

    function testTheLongestHorizonCostsLittleAndReleasesTheWholeSchedule() public {
        MonkeyMinter largest = new MonkeyMinter(governance, minter.MAX_PERIOD_BUDGET(), 0);
        uint256 before = gasleft();
        uint256 whole = largest.released(type(uint256).max);
        assertLt(before - gasleft(), 20_000, "113 halvings' steps, with the call");
        assertEq(whole, _sumOfEndedBudgets(minter.MAX_PERIOD_BUDGET(), type(uint256).max / PERIOD));

        // The deployment's budget halves to its last base unit in era 76, which ends the schedule.
        before = gasleft();
        whole = minter.released(type(uint256).max);
        assertLt(before - gasleft(), 20_000, "77 halvings' steps, with a cold call");
        assertEq(whole, minter.released(start + 77 * ERA));
        assertEq(whole, minter.released(start + 77 * ERA - PERIOD) + 1);
        assertEq(whole, _sumOfEndedBudgets(BUDGET, 77 * 26_280));
    }

    /// The budgets of periods `0` to `periods - 1`, from the closed form `sum(B >> i, i < k) = 2B - s(B) -
    /// 2(B >> k) + s(B >> k)`, `s` the count of set bits, apart from the minter's loop.
    function _sumOfEndedBudgets(uint256 budget, uint256 periods) private pure returns (uint256) {
        uint256 eras = periods / 26_280;
        uint256 last = eras < 256 ? budget >> eras : 0;
        uint256 whole = 2 * budget + _bits(last) - _bits(budget) - 2 * last;
        return 26_280 * whole + last * (periods % 26_280);
    }

    function _bits(uint256 value) private pure returns (uint256 count) {
        for (; value != 0; value &= value - 1) {
            ++count;
        }
    }

    function _count(string memory key) private view returns (uint256 count) {
        while (vm.keyExistsJson(fixture, string.concat(key, "[", vm.toString(count), "]"))) ++count;
    }

    function _vault(uint256 key) private returns (Vault) {
        return Vaults.deploy(
            IERC20(address(1)),
            vm.addr(key),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            CheckpointStore.Terms(STAMP_TOLERANCE, WINDOW, YOUNG_CAP_BPS, YOUNG_FOR, NO_HOLDS, MAX_INTERVAL),
            new address[](0)
        );
    }

    function _leaf(address account, uint256 entitled) private pure returns (bytes32) {
        bytes32 key = keccak256(abi.encodePacked(ENTITLEMENT_LEAF, account));
        return keccak256(abi.encodePacked(bytes1(0x00), key, keccak256(abi.encode(entitled))));
    }

    /// @dev Posts a one-leaf root as the followed vault's next checkpoint.
    function _post(bytes32 root) private {
        _sign(vault, KEY, ++seq, root);
    }

    /// @dev Posts the checkpoint at `checkpointSeq` with `root` to `to`, signed by `key`, and moves past its
    /// challenge window.
    function _sign(Vault to, uint256 key, uint64 checkpointSeq, bytes32 root) private {
        postNextCheckpoint(to, checkpointSeq, root, key);
        vm.warp(block.timestamp + WINDOW);
    }
}
