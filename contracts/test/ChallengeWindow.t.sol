// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20Errors} from "@openzeppelin-contracts/interfaces/draft-IERC6093.sol";
import {TimelockController} from "@openzeppelin-contracts/governance/TimelockController.sol";

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {Vault} from "../src/Vault.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {TreeBuilder} from "./helpers/TreeBuilder.sol";
import {WithdrawalTest} from "./helpers/WithdrawalTest.sol";
import {
    CHALLENGE_WINDOW,
    MAX_INTERVAL,
    NO_HOLDS,
    STAMP_TOLERANCE,
    YOUNG_FOR,
    postNextCheckpoint
} from "./helpers/CheckpointSigning.sol";
import {Vaults} from "./helpers/Vaults.sol";

/// Nothing proven against a checkpoint pays inside its challenge window, and withdrawals and distribution claims
/// against checkpoints younger than a day share a cap of a tenth of what the vault would hold without them per
/// rolling 24 hours, past which a payment waits until its checkpoint is a day old.
contract ChallengeWindowTest is WithdrawalTest {
    uint16 internal constant CAP_BPS = 1_000;
    uint256 internal constant HELD = 1_000_000e6;
    uint8 internal constant APPROVAL_LEAF = 32;
    uint8 internal constant DISTRIBUTION_LEAF = 13;

    address internal staker = makeAddr("staker");
    CheckpointStore internal store;
    bytes32[] internal keys;
    bytes32[] internal values;

    function setUp() public override {
        super.setUp();
        vault = _deploy(
            usdc, CheckpointStore.Terms(STAMP_TOLERANCE, CHALLENGE_WINDOW, CAP_BPS, YOUNG_FOR, NO_HOLDS, MAX_INTERVAL)
        );
        store = vault.checkpointStore();
        usdc.mint(address(vault), HELD);
    }

    // ── The window ──

    function test_aWithdrawalPaysOnlyOnceItsCheckpointsWindowHasPassed() public {
        uint256 index = _approvalLeaf(0, 100e6);
        _postTree(10);
        uint256 payableFrom = block.timestamp + CHALLENGE_WINDOW;
        assertEq(store.payableFrom(10), payableFrom);
        vm.expectRevert(abi.encodeWithSelector(Vault.ChallengeWindowOpen.selector, uint64(10), payableFrom));
        _withdraw(0, 100e6, 10, index);
        vm.warp(payableFrom - 1);
        vm.expectRevert(abi.encodeWithSelector(Vault.ChallengeWindowOpen.selector, uint64(10), payableFrom));
        _withdraw(0, 100e6, 10, index);
        assertFalse(vault.usedNonces(trader, 0), "a refused withdrawal uses no nonce");
        vm.warp(payableFrom);
        _withdraw(0, 100e6, 10, index);
        assertEq(usdc.balanceOf(trader), 100e6);
    }

    function test_aDistributionClaimAndItsClaimRootWaitForTheWindow() public {
        uint256 index = _distributionLeaf(50e6);
        bytes32 root = _postTree(10);
        uint256 payableFrom = block.timestamp + CHALLENGE_WINDOW;
        bytes memory open = abi.encodeWithSelector(Vault.ChallengeWindowOpen.selector, uint64(10), payableFrom);
        vm.expectRevert(open);
        vault.claimRoot(10);
        vm.expectRevert(open);
        vault.claimDistribution(staker, 50e6, 10, TreeBuilder.proof(keys, values, index));
        vm.warp(payableFrom);
        assertEq(vault.claimRoot(10), root);
        assertEq(vault.claimDistribution(staker, 50e6, 10, TreeBuilder.proof(keys, values, index)), 50e6);
        assertEq(usdc.balanceOf(staker), 50e6);
    }

    /// A claim the vault would never pay is refused for that reason first, not for a window that waiting ends.
    function test_aRetiredSignerOrAnEndedEpochIsNamedBeforeTheWindow() public {
        uint256 index = _distributionLeaf(50e6);
        _postTree(10);
        bytes32[] memory proof = TreeBuilder.proof(keys, values, index);
        vm.prank(multisig);
        vault.retireSigner();
        vm.expectRevert(Vault.NoSigner.selector);
        vault.claimRoot(10);
        vm.expectRevert(Vault.NoSigner.selector);
        vault.claimDistribution(staker, 50e6, 10, proof);
        _govern(address(vault), abi.encodeCall(Vault.setSigner, (vm.addr(KEY), TEST_PQ_KEY)));
        vm.expectRevert(Vault.InvalidSignerEpoch.selector);
        vault.claimRoot(10);
        vm.expectRevert(Vault.InvalidSignerEpoch.selector);
        vault.claimDistribution(staker, 50e6, 10, proof);
    }

    /// A withdrawal or distribution claim the vault would never pay, for its proof, its signer or what was already
    /// claimed, is refused for that reason inside the window and past the cap, which only then apply.
    function test_aPaymentsOwnRefusalIsNamedBeforeTheWindowAndTheCap() public {
        uint256 big = _approvalLeaf(0, 100_000e6);
        uint256 approval = _approvalLeaf(1, 100e6);
        uint256 claim = _distributionLeaf(50e6);
        uint256 posted = block.timestamp;
        _postTree(10);
        bytes32[] memory proof = TreeBuilder.proof(keys, values, claim);
        // Inside checkpoint 10's window.
        vm.expectRevert(Vault.InvalidApprovalProof.selector);
        _withdraw(1, 99e6, 10, approval);
        vm.expectRevert(Vault.InvalidEntitlementProof.selector);
        vault.claimDistribution(staker, 49e6, 10, proof);

        // Past the window, a withdrawal fills the cap while checkpoint 10 is young: a valid claim waits for the
        // cap, and an invalid one is refused for itself.
        vm.warp(posted + CHALLENGE_WINDOW);
        _withdraw(0, 100_000e6, 10, big);
        assertEq(store.youngCapRoom(), 0);
        vm.expectRevert(
            abi.encodeWithSelector(Vault.YoungCheckpointCapReached.selector, uint64(10), posted + YOUNG_FOR)
        );
        vault.claimDistribution(staker, 50e6, 10, proof);
        vm.expectRevert(Vault.InvalidApprovalProof.selector);
        _withdraw(1, 99e6, 10, approval);
        vm.expectRevert(Vault.InvalidEntitlementProof.selector);
        vault.claimDistribution(staker, 49e6, 10, proof);

        // Checkpoint 10, a day old, pays the claim; checkpoint 11, posted then and past its window, is young while
        // the cap is still full, and a second claim is refused as already paid and a retired signer named first.
        vm.warp(posted + YOUNG_FOR);
        vault.claimDistribution(staker, 50e6, 10, proof);
        _postTree(11);
        vm.warp(posted + YOUNG_FOR + CHALLENGE_WINDOW);
        vm.expectRevert(
            abi.encodeWithSelector(Vault.YoungCheckpointCapReached.selector, uint64(11), posted + 2 * YOUNG_FOR)
        );
        _withdraw(1, 100e6, 11, approval);
        vm.expectRevert(abi.encodeWithSelector(Vault.NothingToClaim.selector, 50e6, 50e6));
        vault.claimDistribution(staker, 50e6, 11, proof);
        vm.prank(multisig);
        vault.retireSigner();
        vm.expectRevert(Vault.InvalidWithdrawalSigner.selector);
        _withdraw(1, 100e6, 11, approval);
    }

    /// A withdrawal pause, which waiting for a window or the cap does not end, is named before them and after a claim's
    /// own refusals: a valid claim inside its checkpoint's window, and one past the full cap, is refused for the pause,
    /// and pays once it is lifted.
    function test_aPauseIsNamedBeforeAClaimsWindowAndTheCap() public {
        uint256 big = _approvalLeaf(0, 100_000e6);
        uint256 claim = _distributionLeaf(50e6);
        bytes32[] memory proof = TreeBuilder.proof(keys, values, claim);
        address[] memory targets = new address[](1);
        targets[0] = address(vault);
        bytes[] memory pause = new bytes[](1);
        pause[0] = abi.encodeCall(Vault.setPauses, (false, true));
        bytes32 salt = _scheduleBatch(targets, pause);
        uint256 paused = block.timestamp + GOVERNANCE_DELAY;

        // Checkpoint 10 is past its window and young, a withdrawal against it fills the cap, and checkpoint 11 is
        // inside its window when the pause takes effect.
        vm.warp(paused - 2 * CHALLENGE_WINDOW);
        _postTree(10);
        uint256 uncappedFrom = block.timestamp + YOUNG_FOR;
        vm.warp(paused - CHALLENGE_WINDOW);
        _withdraw(0, 100_000e6, 10, big);
        assertEq(store.youngCapRoom(), 0);
        vm.warp(paused - CHALLENGE_WINDOW / 2);
        _postTree(11);
        vm.warp(paused);
        vm.expectRevert(abi.encodeWithSelector(Vault.YoungCheckpointCapReached.selector, uint64(10), uncappedFrom));
        vault.claimDistribution(staker, 50e6, 10, proof);
        bytes memory open =
            abi.encodeWithSelector(Vault.ChallengeWindowOpen.selector, uint64(11), paused + CHALLENGE_WINDOW / 2);
        vm.expectRevert(open);
        vault.claimDistribution(staker, 50e6, 11, proof);

        _executeBatch(targets, pause, salt);
        assertTrue(vault.withdrawalsPaused());
        // A claim the vault would never pay is still refused for itself first.
        vm.expectRevert(Vault.InvalidEntitlementProof.selector);
        vault.claimDistribution(staker, 49e6, 10, proof);
        vm.expectRevert(Vault.WithdrawalsPaused.selector);
        vault.claimDistribution(staker, 50e6, 10, proof);
        vm.expectRevert(Vault.WithdrawalsPaused.selector);
        vault.claimDistribution(staker, 50e6, 11, proof);

        _govern(address(vault), abi.encodeCall(Vault.setPauses, (false, false)));
        assertEq(vault.claimDistribution(staker, 50e6, 11, proof), 50e6);
        assertEq(usdc.balanceOf(staker), 50e6);
    }

    function test_anOlderCheckpointPastItsWindowPaysWhileANewerIsInsideItsOwn() public {
        uint256 first = _approvalLeaf(0, 1e6);
        uint256 second = _approvalLeaf(1, 1e6);
        _postTree(10);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        _postTree(11);
        vm.expectRevert(
            abi.encodeWithSelector(Vault.ChallengeWindowOpen.selector, uint64(11), block.timestamp + CHALLENGE_WINDOW)
        );
        _withdraw(0, 1e6, 11, first);
        _withdraw(0, 1e6, 10, first);
        _withdraw(1, 1e6, 10, second);
        assertEq(usdc.balanceOf(trader), 2e6);
    }

    // ── The cap on payments against young checkpoints ──

    function test_withdrawalsAndClaimsAgainstYoungCheckpointsShareTheCapThenWaitADay() public {
        uint256 big = _approvalLeaf(0, 60_000e6);
        uint256 rest = _approvalLeaf(1, 40_000e6);
        uint256 over = _approvalLeaf(2, 1e6);
        uint256 claim = _distributionLeaf(5e6);
        _postTree(10);
        uint256 uncappedFrom = block.timestamp + YOUNG_FOR;
        assertEq(store.uncappedFrom(10), uncappedFrom);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        assertEq(store.youngCapRoom(), HELD / 10);
        _withdraw(0, 60_000e6, 10, big);
        // A tenth of the vault's USDC now plus what young checkpoints took, less what they took.
        assertEq(store.youngCapRoom(), (HELD - 60_000e6 + 60_000e6) / 10 - 60_000e6);
        _withdraw(1, 40_000e6, 10, rest);
        assertEq(store.youngCapRoom(), 0);

        bytes memory reached =
            abi.encodeWithSelector(Vault.YoungCheckpointCapReached.selector, uint64(10), uncappedFrom);
        vm.expectRevert(reached);
        _withdraw(2, 1e6, 10, over);
        assertFalse(vault.usedNonces(trader, 2), "a capped withdrawal uses no nonce");
        bytes32[] memory proof = TreeBuilder.proof(keys, values, claim);
        vm.expectRevert(reached);
        vault.claimDistribution(staker, 5e6, 10, proof);
        vm.warp(uncappedFrom - 1);
        vm.expectRevert(reached);
        _withdraw(2, 1e6, 10, over);

        // A day after its posting the checkpoint is no longer young, and nothing caps what it proves.
        vm.warp(uncappedFrom);
        _withdraw(2, 1e6, 10, over);
        vault.claimDistribution(staker, 5e6, 10, proof);
        assertEq(usdc.balanceOf(trader), 100_001e6);
        assertEq(usdc.balanceOf(staker), 5e6);
    }

    function test_aPaymentCountsAgainstTheCapForAtLeastTwentyFourHours() public {
        // 1_800_000_000 is a whole hour since the Unix epoch.
        uint256 start = block.timestamp;
        assertEq(start % 1 hours, 0);
        uint256 first = _approvalLeaf(0, 100_000e6);
        uint256 small = _approvalLeaf(1, 1e6);
        _postTree(10);
        // The first payment in the last second of its hour.
        uint256 paidAt = start + 2 hours - 1;
        vm.warp(paidAt);
        _withdraw(0, 100_000e6, 10, first);
        assertEq(store.youngCapRoom(), 0);

        // A young checkpoint 23 hours on: 24 hours after the first payment it still counts.
        vm.warp(start + 23 hours);
        _postTree(11);
        vm.warp(paidAt + 24 hours);
        vm.expectRevert(
            abi.encodeWithSelector(Vault.YoungCheckpointCapReached.selector, uint64(11), start + 23 hours + YOUNG_FOR)
        );
        _withdraw(1, 1e6, 11, small);
        // The hour of that payment leaves the 25 hourly buckets as the 25th hour after it starts.
        vm.warp(paidAt + 24 hours + 1);
        assertEq(store.youngCapRoom(), (HELD - 100_000e6) / 10);
        _withdraw(1, 1e6, 11, small);
        assertEq(store.youngCapRoom(), (HELD - 100_000e6) / 10 - 1e6);
    }

    function test_aDepositRaisesTheCapAndAPaymentAgainstAnOldCheckpointLowersItUncounted() public {
        uint256 old = _approvalLeaf(0, 300_000e6);
        uint256 young = _approvalLeaf(1, 50_000e6);
        _postTree(10);
        vm.warp(block.timestamp + YOUNG_FOR);
        _postTree(11);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        assertEq(store.youngCapRoom(), HELD / 10);

        address payer = makeAddr("payer");
        usdc.mint(payer, 100_000e6);
        vm.startPrank(payer);
        usdc.approve(address(vault), 100_000e6);
        vault.depositToHouse(100_000e6);
        vm.stopPrank();
        assertEq(store.youngCapRoom(), (HELD + 100_000e6) / 10);

        _withdraw(1, 50_000e6, 11, young);
        uint256 balance = HELD + 100_000e6 - 50_000e6;
        assertEq(store.youngCapRoom(), (balance + 50_000e6) / 10 - 50_000e6);
        // Checkpoint 10 is a day old: its payment is not capped and not counted, but the vault holds less.
        _withdraw(0, 300_000e6, 10, old);
        balance -= 300_000e6;
        assertEq(store.youngCapRoom(), (balance + 50_000e6) / 10 - 50_000e6);
    }

    function test_aPaymentTheVaultCannotCoverFailsAtItsTransferNotTheCap() public {
        MockUSDC token = new MockUSDC();
        Vault small = _deploy(
            token, CheckpointStore.Terms(STAMP_TOLERANCE, CHALLENGE_WINDOW, CAP_BPS, YOUNG_FOR, NO_HOLDS, MAX_INTERVAL)
        );
        token.mint(address(small), 10e6);
        uint256 short = _approvalLeaf(0, 11e6);
        uint256 capped = _approvalLeaf(1, 2e6);
        bytes32 root = TreeBuilder.root(keys, values);
        postNextCheckpoint(small, 10, root, KEY);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        vm.expectRevert(
            abi.encodeWithSelector(IERC20Errors.ERC20InsufficientBalance.selector, address(small), 10e6, 11e6)
        );
        _withdrawFrom(small, 0, 11e6, 10, short);
        vm.expectRevert(
            abi.encodeWithSelector(
                Vault.YoungCheckpointCapReached.selector, uint64(10), small.checkpointStore().uncappedFrom(10)
            )
        );
        _withdrawFrom(small, 1, 2e6, 10, capped);
    }

    /// Over any run of withdrawals against a young checkpoint, spread over hours and past a day, each pays or is
    /// refused as a model of the 25 hourly buckets says, and the room the store reports is the model's.
    function testFuzz_theCapHoldsOverAnyRunOfPayments(uint256 seed) public {
        uint256 count = 8;
        uint256[] memory amounts = new uint256[](count);
        for (uint256 i; i < count; ++i) {
            amounts[i] = bound(uint256(keccak256(abi.encode(seed, "amount", i))), 1e6, 100_000e6);
            _approvalLeaf(uint64(i), amounts[i]);
        }
        uint256 posted = block.timestamp;
        _postTree(10);
        vm.warp(posted + CHALLENGE_WINDOW);
        uint256[25] memory hours_;
        uint256[25] memory paid;
        for (uint256 i; i < count; ++i) {
            vm.warp(block.timestamp + uint256(keccak256(abi.encode(seed, "step", i))) % (6 hours));
            uint256 hour = block.timestamp / 1 hours;
            uint256 inWindow;
            for (uint256 b; b < 25; ++b) {
                if (hours_[b] + 25 > hour) inWindow += paid[b];
            }
            uint256 held = usdc.balanceOf(address(vault));
            uint256 cap = (held + inWindow) * CAP_BPS / 10_000;
            assertEq(store.youngCapRoom(), cap > inWindow ? cap - inWindow : 0, "the room is the model's");
            bool young = block.timestamp < posted + YOUNG_FOR;
            if (young && inWindow + amounts[i] > cap) {
                vm.expectRevert(
                    abi.encodeWithSelector(Vault.YoungCheckpointCapReached.selector, uint64(10), posted + YOUNG_FOR)
                );
                _withdraw(uint64(i), amounts[i], 10, i);
                continue;
            }
            _withdraw(uint64(i), amounts[i], 10, i);
            if (young) {
                if (hours_[hour % 25] != hour) (hours_[hour % 25], paid[hour % 25]) = (hour, 0);
                paid[hour % 25] += amounts[i];
            }
        }
    }

    function test_onlyTheVaultSpends() public {
        _approvalLeaf(0, 1e6);
        _postTree(10);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        vm.expectRevert(CheckpointStore.NotVault.selector);
        store.spend(10, 1e6);
        vm.expectRevert(CheckpointStore.UnknownCheckpoint.selector);
        vm.prank(address(vault));
        store.spend(11, 1e6);
    }

    function test_theTimesAreZeroForACheckpointNeverPosted() public view {
        assertEq(store.payableFrom(10), 0);
        assertEq(store.uncappedFrom(10), 0);
    }

    // ── The terms ──

    /// @dev A refused deployment ends its test, so each refused term set has a test of its own, with the deployment
    /// as its last statement.
    function _refuseTerms(CheckpointStore.Terms memory terms) internal {
        vm.expectRevert(CheckpointStore.InvalidChallengeTerms.selector);
        _deploy(usdc, terms);
    }

    function test_aChallengeWindowOfZeroIsRefused() public {
        _refuseTerms(CheckpointStore.Terms(STAMP_TOLERANCE, 0, CAP_BPS, YOUNG_FOR, NO_HOLDS, MAX_INTERVAL));
    }

    function test_aChallengeWindowOverTwelveHoursIsRefused() public {
        _refuseTerms(CheckpointStore.Terms(STAMP_TOLERANCE, 12 hours + 1, CAP_BPS, YOUNG_FOR, NO_HOLDS, MAX_INTERVAL));
    }

    function test_aYoungCapOfZeroIsRefused() public {
        _refuseTerms(CheckpointStore.Terms(STAMP_TOLERANCE, CHALLENGE_WINDOW, 0, YOUNG_FOR, NO_HOLDS, MAX_INTERVAL));
    }

    function test_aYoungCapOverTenThousandBasisPointsIsRefused() public {
        _refuseTerms(
            CheckpointStore.Terms(STAMP_TOLERANCE, CHALLENGE_WINDOW, 10_001, YOUNG_FOR, NO_HOLDS, MAX_INTERVAL)
        );
    }

    function test_aYoungAgeNotPastTheWindowIsRefused() public {
        _refuseTerms(
            CheckpointStore.Terms(STAMP_TOLERANCE, CHALLENGE_WINDOW, CAP_BPS, CHALLENGE_WINDOW, NO_HOLDS, MAX_INTERVAL)
        );
    }

    function test_aYoungAgeOverSevenDaysIsRefused() public {
        _refuseTerms(
            CheckpointStore.Terms(STAMP_TOLERANCE, CHALLENGE_WINDOW, CAP_BPS, 7 days + 1, NO_HOLDS, MAX_INTERVAL)
        );
    }

    function test_theTermsAtTheirBoundsAreTaken() public {
        CheckpointStore.Terms[3] memory taken = [
            CheckpointStore.Terms(STAMP_TOLERANCE, 1, 1, 2, NO_HOLDS, MAX_INTERVAL),
            CheckpointStore.Terms(STAMP_TOLERANCE, 12 hours, 10_000, 7 days, NO_HOLDS, MAX_INTERVAL),
            CheckpointStore.Terms(
                STAMP_TOLERANCE, CHALLENGE_WINDOW, CAP_BPS, CHALLENGE_WINDOW + 1, NO_HOLDS, MAX_INTERVAL
            )
        ];
        for (uint256 i; i < taken.length; ++i) {
            CheckpointStore built = _deploy(usdc, taken[i]).checkpointStore();
            assertEq(
                abi.encode(built.challengeWindow(), built.youngCapBps(), built.youngFor()),
                abi.encode(taken[i].challengeWindow, taken[i].youngCapBps, taken[i].youngFor)
            );
            assertEq(address(built.usdc()), address(usdc));
        }
    }

    function test_theExitPeriodMustOutlastTheWindow() public {
        TimelockController quick = _quickTimelock();
        vm.expectRevert(Vault.InvalidExitSchedule.selector);
        _quickVault(quick, 2 hours);
    }

    function test_anExitPeriodPastTheWindowIsAccepted() public {
        TimelockController quick = _quickTimelock();
        assertEq(_quickVault(quick, 2 hours + 1).exitPeriod(), 2 hours + 1);
    }

    // ── The exit's checkpoint ──

    /// @notice The checkpoint the store gives the exit is the latest posting at least a window old, however the
    /// postings fall: several in one block, gaps of every length, and queries before, between and after them.
    function testFuzz_latestPastWindowIsTheLatestPostingAWindowOld(uint256 seed, uint8 postings, uint32 after_) public {
        uint256 count = bound(postings, 0, 40);
        uint64[] memory seqs = new uint64[](count);
        uint64[] memory times = new uint64[](count);
        for (uint256 i; i < count; ++i) {
            // Gaps of none, under a window, and over one.
            uint256 gap = uint256(keccak256(abi.encode(seed, i))) % 3 == 0
                ? 0
                : uint256(keccak256(abi.encode(seed, i, "gap"))) % (2 * CHALLENGE_WINDOW);
            vm.warp(block.timestamp + gap);
            seqs[i] = uint64(10 + i);
            times[i] = uint64(block.timestamp);
            postNextCheckpoint(vault, seqs[i], keccak256(abi.encode(seqs[i])), KEY);
        }
        vm.warp(block.timestamp + bound(after_, 0, 3 * CHALLENGE_WINDOW));
        (bool found, uint64 seq, bytes32 root, uint64 since) = store.latestPastWindow();
        bool expected;
        uint256 at;
        for (uint256 i; i < count; ++i) {
            if (uint256(times[i]) + CHALLENGE_WINDOW <= block.timestamp) (expected, at) = (true, i);
        }
        assertEq(found, expected);
        if (expected) {
            assertEq(abi.encode(seq, root, since), abi.encode(seqs[at], keccak256(abi.encode(seqs[at])), times[at]));
        } else {
            assertEq(abi.encode(seq, root, since), abi.encode(uint64(0), bytes32(0), store.deployedAt()));
        }
    }

    /// @notice To the second: a posting exactly a window old counts, the latest of several in one block is the
    /// one, and an answer many postings back is found.
    function test_latestPastWindowCountsAPostingExactlyAWindowOld() public {
        uint256 start = block.timestamp;
        postNextCheckpoint(vault, 10, keccak256("10"), KEY);
        vm.warp(start + 10);
        postNextCheckpoint(vault, 11, keccak256("11"), KEY);
        postNextCheckpoint(vault, 12, keccak256("12"), KEY);
        for (uint64 seq = 13; seq < 113; ++seq) {
            vm.warp(start + 10 + CHALLENGE_WINDOW + seq);
            postNextCheckpoint(vault, seq, keccak256(abi.encode(seq)), KEY);
        }
        uint64[4] memory expected = [uint64(0), 10, 10, 12];
        uint256[4] memory at = [
            start + CHALLENGE_WINDOW - 1,
            start + CHALLENGE_WINDOW,
            start + 9 + CHALLENGE_WINDOW,
            start + 10 + CHALLENGE_WINDOW
        ];
        for (uint256 i; i < at.length; ++i) {
            vm.warp(at[i]);
            (bool found, uint64 seq,,) = store.latestPastWindow();
            assertEq(found, expected[i] != 0, "found");
            assertEq(seq, expected[i], "seq");
        }
        // After the later postings, the answer is still one of the first three until a later one is a window old.
        vm.warp(start + 10 + CHALLENGE_WINDOW + 13 + CHALLENGE_WINDOW - 1);
        (, uint64 latest,,) = store.latestPastWindow();
        assertEq(latest, 12);
        vm.warp(start + 10 + CHALLENGE_WINDOW + 13 + CHALLENGE_WINDOW);
        (, latest,,) = store.latestPastWindow();
        assertEq(latest, 13);
    }

    // ── Helpers ──

    function _quickTimelock() internal returns (TimelockController) {
        address[] memory roles = new address[](0);
        return new TimelockController(1 hours, roles, roles, address(0));
    }

    /// @dev A vault under `quick` with a two-hour challenge window and `exitPeriod`.
    function _quickVault(TimelockController quick, uint64 exitPeriod) internal returns (Vault) {
        CheckpointStore.Terms memory terms =
            CheckpointStore.Terms(STAMP_TOLERANCE, 2 hours, CAP_BPS, YOUNG_FOR, NO_HOLDS, MAX_INTERVAL);
        return Vaults.deploy(
            usdc,
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            quick,
            multisig,
            exitPeriod,
            1,
            1,
            terms,
            new address[](0)
        );
    }

    function _deploy(MockUSDC token, CheckpointStore.Terms memory terms) internal returns (Vault) {
        return Vaults.deploy(
            token,
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            terms,
            new address[](0)
        );
    }

    /// @dev Adds the trader's approval at `nonce` for `amount`, approved at seq 10, and returns its index.
    function _approvalLeaf(uint64 nonce, uint256 amount) internal returns (uint256 index) {
        index = keys.length;
        keys.push(keccak256(abi.encodePacked(APPROVAL_LEAF, trader, nonce)));
        values.push(keccak256(abi.encode(trader, amount, nonce, uint64(10))));
    }

    /// @dev Adds the staker's cumulative distribution of `entitled` and returns its index.
    function _distributionLeaf(uint256 entitled) internal returns (uint256 index) {
        index = keys.length;
        keys.push(keccak256(abi.encodePacked(DISTRIBUTION_LEAF, staker)));
        values.push(keccak256(abi.encode(entitled)));
    }

    /// @dev Posts the tree as checkpoint `seq` of the vault, leaving the block's time where it is.
    function _postTree(uint64 seq) internal returns (bytes32 root) {
        root = TreeBuilder.root(keys, values);
        postNextCheckpoint(vault, seq, root, KEY);
    }

    function _withdraw(uint64 nonce, uint256 amount, uint64 checkpointSeq, uint256 index) internal {
        _withdrawFrom(vault, nonce, amount, checkpointSeq, index);
    }

    /// @dev Pays the trader's approval at `nonce` from `target` against checkpoint `checkpointSeq`, under an
    /// authorization of the first signer epoch issued now. It calls nothing before `withdraw`, which an expected
    /// revert takes as the next call.
    function _withdrawFrom(Vault target, uint64 nonce, uint256 amount, uint64 checkpointSeq, uint256 index) internal {
        Vault.Withdrawal memory withdrawal =
            Vault.Withdrawal(trader, amount, nonce, 10, 1, uint64(block.timestamp), uint64(block.timestamp + 1 days));
        bytes32[] memory proof = TreeBuilder.proof(keys, values, index);
        target.withdraw(withdrawal, checkpointSeq, proof, _sign(target, withdrawal, KEY), "");
    }
}
