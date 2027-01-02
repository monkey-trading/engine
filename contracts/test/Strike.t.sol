// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {ExitVerifier} from "../src/ExitVerifier.sol";
import {Vault} from "../src/Vault.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {TreeBuilder} from "./helpers/TreeBuilder.sol";
import {WithdrawalTest} from "./helpers/WithdrawalTest.sol";
import {Vaults} from "./helpers/Vaults.sol";
import {
    CHALLENGE_WINDOW,
    checkpointTerms,
    nextCheckpoint,
    postNextCheckpoint,
    signCheckpoint
} from "./helpers/CheckpointSigning.sol";

/// A strike through the vault's dispute contracts: the set named at deployment and grown only by the timelock; the
/// struck epoch's checkpoints inside their window refused with every later one, the latest moved back, and a struck
/// checkpoint read as never posted wherever the vault reads one; the signer retired and withdrawals and claims
/// paused when the struck key is the vault's current signer, until a later epoch's checkpoint passes its window; and
/// never a checkpoint a payment proved against moved back past.
contract StrikeTest is WithdrawalTest {
    uint8 internal constant APPROVAL_LEAF = 32;
    uint8 internal constant DISTRIBUTION_LEAF = 13;
    uint256 internal constant NEXT_KEY = 0x5678;

    address internal disputer = makeAddr("dispute contract");
    address internal staker = makeAddr("staker");
    CheckpointStore internal store;
    bytes32[] internal keys;
    bytes32[] internal values;

    function setUp() public override {
        super.setUp();
        address[] memory disputes = new address[](1);
        disputes[0] = disputer;
        vault = _deploy(disputes);
        store = vault.checkpointStore();
        usdc.mint(address(vault), 1_000_000e6);
    }

    // ── The dispute contracts ──

    function test_theSetIsNamedAtDeploymentAndTheVaultAnswersForIt() public {
        assertTrue(vault.isDisputeContract(disputer));
        assertTrue(store.isDisputeContract(disputer));
        assertFalse(vault.isDisputeContract(trader));
        address[] memory two = new address[](2);
        (two[0], two[1]) = (disputer, trader);
        vm.expectEmit();
        emit CheckpointStore.DisputeContractAdded(disputer);
        vm.expectEmit();
        emit CheckpointStore.DisputeContractAdded(trader);
        Vault named = _deploy(two);
        assertTrue(named.isDisputeContract(disputer) && named.isDisputeContract(trader));
    }

    function test_theDeploymentRefusesAZeroDisputeContract() public {
        address[] memory zero = new address[](1);
        vm.expectRevert(CheckpointStore.ZeroAddress.selector);
        _deploy(zero);
    }

    function test_theDeploymentRefusesARepeatedDisputeContract() public {
        address[] memory twice = new address[](2);
        (twice[0], twice[1]) = (disputer, disputer);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.AlreadyDisputeContract.selector, disputer));
        _deploy(twice);
    }

    function test_onlyTheTimelockAddsADeployedContractOnceAndNothingRemovesOne() public {
        address added = address(new MockUSDC());
        address other = address(new MockUSDC());
        vm.prank(address(governance));
        vm.expectEmit(address(store));
        emit CheckpointStore.DisputeContractAdded(other);
        store.addDisputeContract(other);
        vm.expectRevert(CheckpointStore.NotGovernance.selector);
        store.addDisputeContract(added);
        vm.prank(multisig);
        vm.expectRevert(CheckpointStore.NotGovernance.selector);
        store.addDisputeContract(added);
        vm.prank(address(governance));
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.NoCode.selector, trader));
        store.addDisputeContract(trader);
        _govern(address(store), abi.encodeCall(CheckpointStore.addDisputeContract, (added)));
        assertTrue(vault.isDisputeContract(added));
        vm.prank(address(governance));
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.AlreadyDisputeContract.selector, added));
        store.addDisputeContract(added);
        // An added contract strikes as the deployment's do.
        vm.prank(added);
        store.strike(1);
        assertTrue(store.epochStruck(1));
    }

    function test_onlyADisputeContractStrikesAndOnlyAnEpochTheVaultBegan() public {
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.NotDisputeContract.selector, address(this)));
        store.strike(1);
        vm.prank(address(vault));
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.NotDisputeContract.selector, address(vault)));
        store.strike(1);
        vm.startPrank(disputer);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.UnknownEpoch.selector, uint64(0)));
        store.strike(0);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.UnknownEpoch.selector, uint64(2)));
        store.strike(2);
        vm.stopPrank();
    }

    // ── What a strike refuses ──

    /// @notice The epoch's checkpoints inside their window go with every one after them; the latest past its window
    /// is the vault's latest again, and the next checkpoint extends it.
    function test_theEpochsCheckpointsInsideTheirWindowAreRefusedAndTheLatestMovesBack() public {
        _postPast(10, "past 10");
        _postPast(20, "past 20");
        postNextCheckpoint(vault, 30, keccak256("young 30"), KEY);
        vm.warp(block.timestamp + 10 minutes);
        postNextCheckpoint(vault, 40, keccak256("young 40"), KEY);
        vm.expectEmit(address(store));
        emit CheckpointStore.CheckpointsStruck(1, disputer, vm.addr(KEY), 30, 2, true, 20, vm.addr(KEY));
        (uint64 refused, bool paused) = _strike(1);
        assertEq(refused, 2);
        assertTrue(paused);
        assertTrue(store.epochStruck(1));
        assertEq(store.latestSeq(), 20);
        assertEq(store.latestRoot(), keccak256("past 20"));
        assertTrue(store.hasCheckpoint());
        for (uint64 seq = 30; seq <= 40; seq += 10) {
            assertFalse(store.hasCheckpointAt(seq));
            assertEq(store.checkpointRoots(seq), bytes32(0));
            assertEq(store.checkpointSignerAt(seq), address(0));
            assertEq(store.checkpointEpochAt(seq), 0);
            assertEq(store.checkpointAt(seq).root, bytes32(0));
            assertEq(store.payableFrom(seq), 0);
            assertEq(store.uncappedFrom(seq), 0);
            vm.expectRevert(CheckpointStore.UnknownCheckpoint.selector);
            store.paymentRoot(seq, false);
        }
        assertTrue(store.hasCheckpointAt(20) && store.hasCheckpointAt(10));
        // The vault's latest checkpoint moved back, and with it the staleness clock: the next names it as its parent.
        _installNext();
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 35, keccak256("resumed 35"));
        assertEq(c.parentSeq, 20);
        assertEq(c.parentRoot, keccak256("past 20"));
        store.postCheckpoint(c, signCheckpoint(address(vault), c, NEXT_KEY), "");
        assertEq(store.latestSeq(), 35);
    }

    /// @notice A struck record stays until its seq is posted again, but the vault never reads it: not between the
    /// checkpoints posted after the strike, and not once a later posting takes its place.
    function test_aStruckCheckpointNeverReadsAsHeldAgain() public {
        _postPast(10, "past 10");
        postNextCheckpoint(vault, 20, keccak256("struck 20"), KEY);
        postNextCheckpoint(vault, 30, keccak256("struck 30"), KEY);
        _strike(1);
        _installNext();
        _postWith(NEXT_KEY, 25, "resumed 25");
        _postWith(NEXT_KEY, 30, "resumed 30");
        _postWith(NEXT_KEY, 40, "resumed 40");
        assertFalse(store.hasCheckpointAt(20), "a struck seq between two posted after the strike");
        assertEq(store.checkpointRoots(20), bytes32(0));
        assertTrue(store.hasCheckpointAt(30), "a struck seq posted again reads as the new checkpoint");
        assertEq(store.checkpointRoots(30), keccak256("resumed 30"));
        assertEq(store.checkpointEpochAt(30), 2);
        assertEq(store.latestSeq(), 40);
    }

    /// @notice With every checkpoint struck the vault holds none: the next is a first checkpoint, whatever a struck
    /// record at seq 0 holds.
    function test_strikingEveryCheckpointLeavesNoneAndTheNextIsAFirst() public {
        postNextCheckpoint(vault, 0, keccak256("struck 0"), KEY);
        postNextCheckpoint(vault, 5, keccak256("struck 5"), KEY);
        uint64 deployedAt = store.deployedAt();
        vm.expectEmit(address(store));
        emit CheckpointStore.CheckpointsStruck(1, disputer, vm.addr(KEY), 0, 2, false, 0, vm.addr(KEY));
        _strike(1);
        assertFalse(store.hasCheckpoint());
        assertEq(store.latestSeq(), 0);
        assertEq(store.latestRoot(), bytes32(0));
        assertEq(store.lastCheckpointAt(), deployedAt);
        assertFalse(store.hasCheckpointAt(0));
        _installNext();
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 3, keccak256("first again"));
        assertFalse(c.hasParent);
        assertEq(c.parentRoot, bytes32(0));
        store.postCheckpoint(c, signCheckpoint(address(vault), c, NEXT_KEY), "");
        assertEq(store.latestRoot(), keccak256("first again"));
    }

    /// @notice A strike of the epoch in force with none of its checkpoints inside the window refuses nothing, and
    /// still retires the signer and pauses.
    function test_anEpochWithNothingInsideTheWindowLosesNoCheckpointButStillPauses() public {
        _postPast(10, "past 10");
        vm.expectEmit(address(store));
        emit CheckpointStore.CheckpointsStruck(1, disputer, vm.addr(KEY), 0, 0, true, 10, vm.addr(KEY));
        (uint64 refused, bool paused) = _strike(1);
        assertEq(refused, 0);
        assertTrue(paused);
        assertEq(store.latestSeq(), 10);
        assertTrue(store.strikePaused());
        assertEq(vault.checkpointSigner(), address(0));
    }

    /// @notice An epoch that is no longer the vault's, under another key, with nothing inside the window loses no
    /// checkpoint, and neither retires the signer in force nor pauses.
    function test_anEarlierEpochUnderAnotherKeyWithNothingYoungLeavesTheSignerInForce() public {
        _postPast(10, "past 10");
        _installNext();
        _postWith(NEXT_KEY, 20, "epoch 2");
        vm.expectEmit(address(store));
        emit CheckpointStore.CheckpointsStruck(1, disputer, vm.addr(KEY), 0, 0, true, 20, address(0));
        (uint64 refused, bool paused) = _strike(1);
        assertEq(refused, 0);
        assertFalse(paused);
        assertTrue(store.epochStruck(1));
        assertFalse(store.epochStruck(2));
        assertTrue(store.keyStruck(vm.addr(KEY)), "the struck epoch's key");
        assertFalse(store.keyStruck(vm.addr(NEXT_KEY)), "the signer in force's key");
        assertEq(vault.checkpointSigner(), vm.addr(NEXT_KEY));
        assertEq(vault.struckEpoch(), 0);
        assertFalse(store.strikePaused());
        assertEq(store.latestSeq(), 20);
    }

    /// @notice An epoch that is no longer the vault's, under another key, loses its checkpoints still inside the
    /// window and every later one; the signer in force, whose history runs through them, is retired with its epoch
    /// marked, and payments pause until a later epoch's checkpoint passes its window.
    function test_anEarlierEpochsYoungCheckpointsRetireTheSignerInForce() public {
        _postPast(10, "past 10");
        postNextCheckpoint(vault, 20, keccak256("epoch 1, young"), KEY);
        _installNext();
        _postWith(NEXT_KEY, 30, "epoch 2, after it");
        vm.expectEmit(address(store));
        emit CheckpointStore.CheckpointsStruck(1, disputer, vm.addr(KEY), 20, 2, true, 10, vm.addr(NEXT_KEY));
        (uint64 refused, bool paused) = _strike(1);
        assertEq(refused, 2, "the earlier epoch's young checkpoint and the one after it");
        assertTrue(paused);
        assertTrue(store.epochStruck(1) && store.epochStruck(2));
        assertTrue(store.keyStruck(vm.addr(KEY)) && store.keyStruck(vm.addr(NEXT_KEY)), "both epochs' keys");
        assertEq(vault.checkpointSigner(), address(0));
        assertEq(vault.struckEpoch(), 2);
        assertEq(store.strikePausedThrough(), 2);
        assertTrue(store.strikePaused());
        assertEq(store.latestSeq(), 10);
    }

    /// @notice An earlier epoch's young checkpoint retires the signer in force though that signer posted nothing yet:
    /// it went on from the refused checkpoint.
    function test_anEarlierEpochsYoungCheckpointRetiresASignerThatPostedNothing() public {
        _postPast(10, "past 10");
        postNextCheckpoint(vault, 20, keccak256("epoch 1, young"), KEY);
        _installNext();
        (uint64 refused, bool paused) = _strike(1);
        assertEq(refused, 1);
        assertTrue(paused);
        assertTrue(store.epochStruck(2));
        assertEq(vault.checkpointSigner(), address(0));
        assertEq(store.latestSeq(), 10);
    }

    /// @notice An earlier epoch whose address the timelock installed again is the signer in force's key: the strike
    /// marks both epochs, retires the signer and pauses.
    function test_anEarlierEpochWhoseKeyIsInstalledAgainRetiresAndPauses() public {
        _postPast(10, "past 10");
        _installNext();
        vm.prank(address(governance));
        vault.setSigner(vm.addr(KEY), TEST_PQ_KEY);
        assertEq(vault.signerEpoch(), 3);
        (, bool paused) = _strike(1);
        assertTrue(paused);
        assertTrue(store.epochStruck(1) && store.epochStruck(3));
        assertFalse(store.epochStruck(2));
        assertEq(store.strikePausedThrough(), 3);
        assertEq(vault.struckEpoch(), 3);
        assertEq(vault.checkpointSigner(), address(0));
    }

    /// @notice A strike after the guardian's retirement neither retires again nor marks the epoch for the vault, so the
    /// schedule's promotion stays closed until the timelock installs a signer; the store still marks it struck.
    function test_aStrikeAfterTheGuardiansRetirementLeavesThePromotionClosed() public {
        vm.prank(multisig);
        vault.retireSigner();
        vm.recordLogs();
        _strike(1);
        assertEq(vm.getRecordedLogs().length, 1, "only the strike's event: the signer was retired already");
        assertEq(vault.struckEpoch(), 0);
        assertTrue(store.epochStruck(1));
        assertTrue(store.strikePaused());
        vm.prank(multisig);
        vm.expectRevert(Vault.NoSigner.selector);
        vault.retireSigner();
        vm.expectRevert(Vault.UnauthorizedGuardian.selector);
        vault.retireSigner();
    }

    function test_theStrikeRetiresTheSignerItsKeyIs() public {
        vm.expectEmit(address(vault));
        emit Vault.SignerRetired(vm.addr(KEY), 1);
        _strike(1);
        assertEq(vault.checkpointSigner(), address(0));
        assertEq(vault.struckEpoch(), 1);
        assertEq(vault.signerAtEpoch(1), vm.addr(KEY), "the epoch's history stays");
        // No checkpoint posts under the retired key.
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 5, keccak256("after"));
        bytes memory signature = signCheckpoint(address(vault), c, KEY);
        vm.expectRevert(CheckpointStore.InvalidCheckpointSigner.selector);
        store.postCheckpoint(c, signature, "");
    }

    // ── Payments ──

    /// @notice A withdrawal paid against a checkpoint past its window stands, the strike moves back past no such
    /// checkpoint, and the paid nonce never pays again; the pause holds every payment until the next epoch's first
    /// checkpoint passes its window, and the first payment after clears it.
    function test_thePauseHoldsPaymentsUntilALaterEpochsCheckpointPassesItsWindow() public {
        uint256 paidIndex = _approvalLeaf(0, 100e6);
        uint256 heldIndex = _approvalLeaf(1, 50e6);
        uint256 claimIndex = _distributionLeaf(30e6);
        _postTree(10);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        _withdraw(1, 0, 100e6, 10, paidIndex, KEY);
        postNextCheckpoint(vault, 20, keccak256("forged 20"), KEY);
        _strike(1);
        assertEq(store.latestSeq(), 10, "the paid checkpoint is the latest left");
        assertTrue(store.hasCheckpointAt(10));

        // The retired signer authorizes nothing, and with a new one the pause holds until its checkpoint is old.
        Vault.Withdrawal memory held = _withdrawal(1, 1, 50e6);
        bytes32[] memory proof = TreeBuilder.proof(keys, values, heldIndex);
        bytes memory oldSignature = _sign(vault, held, KEY);
        vm.expectRevert(Vault.InvalidWithdrawalSigner.selector);
        vault.withdraw(held, 10, proof, oldSignature, "");
        _installNext();
        bytes memory paused = abi.encodeWithSelector(CheckpointStore.StrikePaused.selector, uint64(1));
        vm.expectRevert(paused);
        _withdraw(2, 1, 50e6, 10, heldIndex, NEXT_KEY);
        bytes32[] memory claimProof = TreeBuilder.proof(keys, values, claimIndex);
        vm.expectRevert(Vault.InvalidSignerEpoch.selector);
        vault.claimDistribution(staker, 30e6, 10, claimProof);
        _postTreeWith(30, NEXT_KEY);
        vm.expectRevert(paused);
        _withdraw(2, 1, 50e6, 10, heldIndex, NEXT_KEY);
        vm.expectRevert(abi.encodeWithSelector(Vault.ChallengeWindowOpen.selector, uint64(30), store.payableFrom(30)));
        vault.claimRoot(30);
        vm.warp(store.payableFrom(30) - 1);
        assertTrue(store.strikePaused());
        vm.expectRevert(paused);
        _withdraw(2, 1, 50e6, 10, heldIndex, NEXT_KEY);
        vm.warp(store.payableFrom(30));
        assertFalse(store.strikePaused());
        assertEq(store.strikePausedThrough(), 1, "the pause is cleared by the first payment after it lifts");
        _withdraw(2, 1, 50e6, 30, heldIndex, NEXT_KEY);
        assertEq(store.strikePausedThrough(), 0);
        assertEq(vault.claimDistribution(staker, 30e6, 30, TreeBuilder.proof(keys, values, claimIndex)), 30e6);
        // The nonce paid before the strike stays paid.
        vm.expectRevert(Vault.WithdrawalAlreadyPaid.selector);
        _withdraw(2, 0, 100e6, 30, paidIndex, NEXT_KEY);
        assertEq(usdc.balanceOf(trader), 150e6);
    }

    /// @notice No claim root, the minter's or the distributions', is given while a strike's pause holds: the struck
    /// signer is retired, and a later epoch's checkpoint gives one only once its window, which lifts the pause, passes.
    function test_noClaimRootWhileThePauseHolds() public {
        _postPast(10, "past 10");
        _strike(1);
        vm.expectRevert(Vault.NoSigner.selector);
        vault.claimRoot(10);
        _installNext();
        _postWith(NEXT_KEY, 20, "resumed 20");
        uint256 payableFrom = store.payableFrom(20);
        vm.warp(payableFrom - 1);
        assertTrue(store.strikePaused());
        vm.expectRevert(abi.encodeWithSelector(Vault.ChallengeWindowOpen.selector, uint64(20), payableFrom));
        vault.claimRoot(20);
        // The checkpoint whose window passes is the one that lifts the pause, so its claim root is the first.
        vm.warp(payableFrom);
        assertFalse(store.strikePaused());
        assertEq(vault.claimRoot(20), keccak256("resumed 20"));
    }

    /// @notice A checkpoint of the struck epoch itself, past its window, never lifts the pause.
    function test_onlyALaterEpochsCheckpointLiftsThePause() public {
        _postPast(10, "past 10");
        _strike(1);
        vm.warp(block.timestamp + 30 days);
        assertTrue(store.strikePaused(), "the struck epoch's own past checkpoint does not lift it");
        _installNext();
        _postWith(NEXT_KEY, 20, "resumed 20");
        assertTrue(store.strikePaused());
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        assertFalse(store.strikePaused());
    }

    // ── The exit ──

    /// @notice A struck checkpoint is never the exit's: the exit takes the latest held one past its window.
    function test_theExitTakesNoStruckCheckpoint() public {
        _postPast(10, "past 10");
        postNextCheckpoint(vault, 20, keccak256("struck 20"), KEY);
        _strike(1);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        (bool found, uint64 seq, bytes32 root,) = store.latestPastWindow();
        assertTrue(found);
        assertEq(seq, 10);
        assertEq(root, keccak256("past 10"));
        vm.warp(block.timestamp + EXIT_PERIOD);
        vm.expectRevert(Vault.InvalidExitProof.selector);
        vault.startExit(ExitVerifier.ExitTerms(0, 0, 0, 0, 0, 0, new uint64[](0)), new bytes32[](0));
    }

    // ── Fuzz ──

    /// @notice However the postings fall around the window and a signer change, a strike of the first epoch refuses
    /// its checkpoints inside the window with every later one, none past the window, and leaves the latest the last
    /// checkpoint before them; and it retires and pauses while the first epoch's key is in force or it refused any.
    function testFuzz_aStrikeRefusesOnlyTheYoungSuffix(uint8 oldCount, uint8 youngCount, bool rotate, uint8 rotateAt)
        public
    {
        oldCount = uint8(bound(oldCount, 0, 6));
        youngCount = uint8(bound(youngCount, 0, 6));
        rotateAt = uint8(bound(rotateAt, 0, youngCount));
        uint64 seq = 1;
        for (uint256 i; i < oldCount; ++i) {
            _postWith(KEY, seq, string(abi.encode(seq)));
            ++seq;
            vm.warp(block.timestamp + 5 minutes);
        }
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        uint64 lastOld = seq - 1;
        uint256 key = KEY;
        uint64 firstYoungOfFirstEpoch;
        for (uint256 i; i <= youngCount; ++i) {
            if (rotate && i == rotateAt && key == KEY) {
                _installNext();
                key = NEXT_KEY;
            }
            if (i == youngCount) break;
            if (key == KEY && firstYoungOfFirstEpoch == 0) firstYoungOfFirstEpoch = seq;
            _postWith(key, seq, string(abi.encode(seq)));
            ++seq;
            vm.warp(block.timestamp + 1 minutes);
        }
        uint64 lastPosted = seq - 1;
        (uint64 refused, bool paused) = _strike(1);
        uint64 keptThrough = firstYoungOfFirstEpoch == 0 ? lastPosted : firstYoungOfFirstEpoch - 1;
        assertEq(refused, lastPosted - keptThrough);
        assertGe(keptThrough, lastOld, "nothing past its window is refused");
        assertEq(paused, !rotate || refused != 0);
        assertEq(vault.checkpointSigner() == address(0), paused);
        assertEq(store.strikePaused(), paused);
        assertEq(store.hasCheckpoint(), keptThrough != 0);
        assertEq(store.latestSeq(), keptThrough);
        for (uint64 s = 1; s <= lastPosted; ++s) {
            assertEq(store.hasCheckpointAt(s), s <= keptThrough);
        }
    }

    // ── Helpers ──

    function _deploy(address[] memory disputes) internal returns (Vault) {
        return Vaults.deploy(
            usdc,
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            checkpointTerms(),
            disputes
        );
    }

    function _strike(uint64 epoch) internal returns (uint64 refused, bool paused) {
        vm.prank(disputer);
        return store.strike(epoch);
    }

    /// @dev Installs `NEXT_KEY` in the next epoch as the timelock does, with no time passing, as a promotion would.
    function _installNext() internal {
        vm.prank(address(governance));
        vault.setSigner(vm.addr(NEXT_KEY), TEST_PQ_KEY);
    }

    /// @dev Posts the checkpoint at `seq` with root `keccak256(label)` and moves past its window.
    function _postPast(uint64 seq, string memory label) internal {
        postNextCheckpoint(vault, seq, keccak256(bytes(label)), KEY);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
    }

    function _postWith(uint256 key, uint64 seq, string memory label) internal {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, seq, keccak256(bytes(label)));
        store.postCheckpoint(c, signCheckpoint(address(vault), c, key), "");
    }

    function _approvalLeaf(uint64 nonce, uint256 amount) internal returns (uint256 index) {
        index = keys.length;
        keys.push(keccak256(abi.encodePacked(APPROVAL_LEAF, trader, nonce)));
        values.push(keccak256(abi.encode(trader, amount, nonce, uint64(10))));
    }

    function _distributionLeaf(uint256 entitled) internal returns (uint256 index) {
        index = keys.length;
        keys.push(keccak256(abi.encodePacked(DISTRIBUTION_LEAF, staker)));
        values.push(keccak256(abi.encode(entitled)));
    }

    function _postTree(uint64 seq) internal {
        postNextCheckpoint(vault, seq, TreeBuilder.root(keys, values), KEY);
    }

    function _postTreeWith(uint64 seq, uint256 key) internal {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, seq, TreeBuilder.root(keys, values));
        store.postCheckpoint(c, signCheckpoint(address(vault), c, key), "");
    }

    function _withdrawal(uint64 epoch, uint64 nonce, uint256 amount) internal view returns (Vault.Withdrawal memory) {
        return
            Vault.Withdrawal(
                trader, amount, nonce, 10, epoch, uint64(block.timestamp), uint64(block.timestamp + 1 days)
            );
    }

    /// @dev Pays the trader's approval at `nonce` against checkpoint `checkpointSeq` under an authorization of
    /// `epoch` signed by `key`; it calls nothing before `withdraw`, which an expected revert takes.
    function _withdraw(uint64 epoch, uint64 nonce, uint256 amount, uint64 checkpointSeq, uint256 index, uint256 key)
        internal
    {
        Vault.Withdrawal memory withdrawal = _withdrawal(epoch, nonce, amount);
        bytes32[] memory proof = TreeBuilder.proof(keys, values, index);
        vault.withdraw(withdrawal, checkpointSeq, proof, _sign(vault, withdrawal, key), "");
    }
}
