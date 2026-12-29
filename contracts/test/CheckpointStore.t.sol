// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {ExitVerifier} from "../src/ExitVerifier.sol";
import {Vault} from "../src/Vault.sol";
import {WithdrawalTest} from "./helpers/WithdrawalTest.sol";
import {TEST_PQ_KEY, acceptingPqVerifier, encodingPqVerifier, pqSign} from "./mocks/MockPqVerifier.sol";
import {Vaults} from "./helpers/Vaults.sol";
import {
    CHALLENGE_WINDOW,
    MAX_INTERVAL,
    NO_HOLDS,
    STAMP_TOLERANCE,
    YOUNG_CAP_BPS,
    YOUNG_FOR,
    checkpointDigestOf,
    checkpointPreimage,
    nextCheckpoint,
    postNextCheckpoint,
    signCheckpoint
} from "./helpers/CheckpointSigning.sol";

/// The vault's checkpoint store: where the vault deploys it, the `engine.checkpoint.v3` digest, each refusal in the
/// order `postCheckpoint` checks them, everything a checkpoint keeps, and the vault's payouts, claims and exit
/// reading their roots from it.
contract CheckpointStoreTest is WithdrawalTest {
    uint64 internal constant TOLERANCE_MS = uint64(STAMP_TOLERANCE) * 1000;

    CheckpointStore internal store;

    function setUp() public override {
        super.setUp();
        store = vault.checkpointStore();
    }

    // ── Deployment ──

    /// The vault creates its exit verifier at its CREATE nonce 1, naming the vault as its deployer, and its store at
    /// nonce 2, where the trading server derives it.
    function test_theVaultCreatesItsExitVerifierAndStoreAtNoncesOneAndTwo() public view {
        assertEq(address(vault.exitVerifier()), vm.computeCreateAddress(address(vault), 1));
        assertEq(address(vault.exitVerifier().vault()), address(vault), "the exit verifier names the vault");
        assertEq(address(store), vm.computeCreateAddress(address(vault), 2));
        assertEq(address(store.vault()), address(vault));
        assertEq(store.stampTolerance(), STAMP_TOLERANCE);
        assertFalse(store.hasCheckpoint());
        assertEq(store.lastCheckpointAt(), block.timestamp, "the deployment's block time before the first");
        assertEq(vault.lastCheckpointAt(), block.timestamp);
    }

    /// The vault creates its exit verifier only from the blueprint its code pins: not from no code, nor from another
    /// contract's creation code behind the same marker byte. Each refusal ends its test, since a test's contract
    /// creations run through `vm.deployCode`, whose revert ends the test.
    function test_theVaultRefusesABlueprintWithNoCode() public {
        vm.expectRevert(Vault.WrongExitVerifierBlueprint.selector);
        _deployWith(makeAddr("no code"));
    }

    function test_theVaultRefusesAnImpostorBlueprint() public {
        address impostor = makeAddr("impostor blueprint");
        vm.etch(impostor, bytes.concat(hex"fe", type(ImpostorExitVerifier).creationCode));
        vm.expectRevert(Vault.WrongExitVerifierBlueprint.selector);
        _deployWith(impostor);
    }

    function test_theVaultCreatesItsExitVerifierFromThePinnedBlueprint() public {
        Vault created = _deployWith(Vaults.exitVerifierBlueprint());
        assertEq(address(created.exitVerifier().vault()), address(created));
    }

    function testFuzz_theToleranceIsAMinuteToThirtyDays(uint64 tolerance) public {
        if (tolerance < 60 || tolerance > 30 days) {
            vm.expectRevert(CheckpointStore.InvalidStampTolerance.selector);
            _deploy(tolerance);
        } else {
            assertEq(_deploy(tolerance).checkpointStore().stampTolerance(), tolerance);
        }
    }

    function test_theToleranceBoundsAreInclusive() public {
        assertEq(_deploy(60).checkpointStore().stampTolerance(), 60);
        assertEq(_deploy(30 days).checkpointStore().stampTolerance(), 30 days);
    }

    function test_aToleranceUnderTheMinimumIsRefused() public {
        vm.expectRevert(CheckpointStore.InvalidStampTolerance.selector);
        _deploy(59);
    }

    function test_aToleranceOverTheMaximumIsRefused() public {
        vm.expectRevert(CheckpointStore.InvalidStampTolerance.selector);
        _deploy(30 days + 1);
    }

    // ── The digest ──

    /// @notice The store's digest is every field packed after the domain, the chain and the vault's address, as
    ///         the node signs it; the store's own address is not in it.
    function testFuzz_theDigestIsEveryFieldPacked(CheckpointStore.Checkpoint memory c) public view {
        bytes memory preimage = checkpointPreimage(address(vault), c);
        assertEq(preimage.length, 323);
        assertEq(store.checkpointDigest(c), keccak256(preimage));
        assertTrue(store.checkpointDigest(c) != checkpointDigestOf(address(store), c));
    }

    // ── Refusals, in the order they are checked ──

    /// @notice Once the exit has started nothing posts, a checkpoint otherwise valid or one wrong in every way.
    function test_theExitStopsEveryCheckpoint() public {
        vm.warp(block.timestamp + EXIT_PERIOD);
        CheckpointStore.Checkpoint memory valid = nextCheckpoint(vault, 5, keccak256("root 5"));
        bytes memory signature = signCheckpoint(address(vault), valid, KEY);
        CheckpointStore.Checkpoint memory wrong = nextCheckpoint(vault, 5, keccak256("root 5"));
        (wrong.hasParent, wrong.epoch, wrong.stamp) = (true, 9, 0);
        _startExitWithNoTerms();
        vm.expectRevert(CheckpointStore.ExitActive.selector);
        store.postCheckpoint(valid, signature, "");
        vm.expectRevert(CheckpointStore.ExitActive.selector);
        store.postCheckpoint(wrong, "", "");
        assertFalse(vault.hasCheckpoint());
    }

    function test_aCheckpointMustExtendTheLatest() public {
        _post(vault, 5, keccak256("root 5"), KEY);
        for (uint64 seq = 0; seq <= 5; ++seq) {
            CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, seq, keccak256("again"));
            bytes memory signature = signCheckpoint(address(vault), c, KEY);
            vm.expectRevert(CheckpointStore.CheckpointNotExtended.selector);
            store.postCheckpoint(c, signature, "");
        }
    }

    function test_aCheckpointMustNameTheLatestAsItsParent() public {
        CheckpointStore.Checkpoint memory orphan = nextCheckpoint(vault, 5, keccak256("root 5"));
        orphan.hasParent = true;
        _expectParentMismatch(orphan);
        _post(vault, 5, keccak256("root 5"), KEY);
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 6, keccak256("root 6"));
        c.hasParent = false;
        _expectParentMismatch(c);
        c = nextCheckpoint(vault, 6, keccak256("root 6"));
        c.parentSeq = 4;
        _expectParentMismatch(c);
        c = nextCheckpoint(vault, 6, keccak256("root 6"));
        c.parentRoot = keccak256("root 4");
        _expectParentMismatch(c);
    }

    /// @notice A checkpoint names the signer epoch it was signed under, which must be the one in force: one signed
    ///         before a rotation does not post after it, even when the rotation reinstalls the same address.
    function test_aCheckpointMustNameTheEpochInForce() public {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 5, keccak256("root 5"));
        c.epoch = 2;
        bytes memory signature = signCheckpoint(address(vault), c, KEY);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.EpochNotCurrent.selector, 2, 1));
        store.postCheckpoint(c, signature, "");

        _govern(address(vault), abi.encodeCall(Vault.setSigner, (vm.addr(KEY), TEST_PQ_KEY)));
        assertEq(vault.signerEpoch(), 2);
        c = nextCheckpoint(vault, 5, keccak256("root 5"));
        c.epoch = 1;
        signature = signCheckpoint(address(vault), c, KEY);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.EpochNotCurrent.selector, 1, 2));
        store.postCheckpoint(c, signature, "");
        c.epoch = 2;
        store.postCheckpoint(c, signCheckpoint(address(vault), c, KEY), "");
        assertEq(store.checkpointEpochAt(5), 2);
    }

    function test_aStampMoreThanTheToleranceBeforeTheBlockIsRefused() public {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 5, keccak256("root 5"));
        c.stamp = _nowMs() - TOLERANCE_MS - 1;
        _expectStampOutOfBounds(c);
    }

    function test_aStampMoreThanTheToleranceAfterTheBlockIsRefused() public {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 5, keccak256("root 5"));
        c.stamp = _nowMs() + TOLERANCE_MS + 1;
        _expectStampOutOfBounds(c);
    }

    function test_aStampExactlyTheToleranceFromTheBlockPosts() public {
        CheckpointStore.Checkpoint memory early = nextCheckpoint(vault, 5, keccak256("root 5"));
        early.stamp = _nowMs() - TOLERANCE_MS;
        store.postCheckpoint(early, signCheckpoint(address(vault), early, KEY), "");
        CheckpointStore.Checkpoint memory late = nextCheckpoint(vault, 6, keccak256("root 6"));
        late.stamp = _nowMs() + TOLERANCE_MS;
        store.postCheckpoint(late, signCheckpoint(address(vault), late, KEY), "");
        assertEq(store.checkpointAt(5).stamp, early.stamp);
        assertEq(store.checkpointAt(6).stamp, late.stamp);
    }

    function testFuzz_aStampPostsOnlyWithinTheToleranceOfTheBlock(uint64 stamp, bool near) public {
        uint256 nowMs = _nowMs();
        if (near) stamp = uint64(bound(stamp, nowMs - 2 * uint256(TOLERANCE_MS), nowMs + 2 * uint256(TOLERANCE_MS)));
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 5, keccak256("root 5"));
        c.stamp = stamp;
        bytes memory signature = signCheckpoint(address(vault), c, KEY);
        if (uint256(stamp) + TOLERANCE_MS < nowMs || uint256(stamp) > nowMs + TOLERANCE_MS) {
            vm.expectRevert(abi.encodeWithSelector(CheckpointStore.StampOutOfBounds.selector, stamp, block.timestamp));
            store.postCheckpoint(c, signature, "");
            assertFalse(store.hasCheckpoint());
        } else {
            store.postCheckpoint(c, signature, "");
            assertEq(store.checkpointAt(5).stamp, stamp);
        }
    }

    function test_aStampEarlierThanItsParentsIsRefused() public {
        CheckpointStore.Checkpoint memory parent = nextCheckpoint(vault, 5, keccak256("root 5"));
        store.postCheckpoint(parent, signCheckpoint(address(vault), parent, KEY), "");
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 6, keccak256("root 6"));
        c.stamp = parent.stamp - 1;
        bytes memory signature = signCheckpoint(address(vault), c, KEY);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.StampBeforeParent.selector, c.stamp, parent.stamp));
        store.postCheckpoint(c, signature, "");
        c.stamp = parent.stamp;
        store.postCheckpoint(c, signCheckpoint(address(vault), c, KEY), "");
        assertEq(vault.latestSeq(), 6, "a stamp equal to its parent's posts");
    }

    function test_anotherKeysEcdsaSignatureIsRefused() public {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 5, keccak256("root 5"));
        bytes memory forged = signCheckpoint(address(vault), c, KEY + 1);
        vm.expectRevert(CheckpointStore.InvalidCheckpointSigner.selector);
        store.postCheckpoint(c, forged, "");
        c.sealLink = keccak256("another link");
        bytes memory altered = signCheckpoint(address(vault), nextCheckpoint(vault, 5, keccak256("root 5")), KEY);
        vm.expectRevert(CheckpointStore.InvalidCheckpointSigner.selector);
        store.postCheckpoint(c, altered, "");
    }

    function test_anMlDsaHalfTheVerifierRefusesIsRefused() public {
        _govern(address(vault), abi.encodeCall(Vault.setPqVerifier, (encodingPqVerifier())));
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 5, keccak256("root 5"));
        bytes32 digest = checkpointDigestOf(address(vault), c);
        bytes memory signature = signCheckpoint(address(vault), c, KEY);
        bytes memory otherKeys = pqSign(keccak256("another key"), digest);
        vm.expectRevert(CheckpointStore.InvalidPqSignature.selector);
        store.postCheckpoint(c, signature, otherKeys);
        vm.expectRevert(CheckpointStore.InvalidPqSignature.selector);
        store.postCheckpoint(c, signature, "");
        store.postCheckpoint(c, signature, pqSign(TEST_PQ_KEY, digest));
        assertEq(vault.latestSeq(), 5);
    }

    /// @notice A checkpoint at the largest seq is refused: no checkpoint could extend it, and no hold could name it.
    function test_aCheckpointAtTheLargestSeqIsRefused() public {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, type(uint64).max, keccak256("root"));
        vm.expectRevert(CheckpointStore.CheckpointNotExtended.selector);
        store.postCheckpoint(c, "", "");
    }

    /// @notice A checkpoint wrong in every way is refused for the first check it fails, and each fix moves the
    ///         refusal to the next check, until it posts.
    function test_theChecksRunInTheirOrder() public {
        _govern(address(vault), abi.encodeCall(Vault.setPqVerifier, (encodingPqVerifier())));
        CheckpointStore.Checkpoint memory parent = nextCheckpoint(vault, 10, keccak256("root 10"));
        bytes32 parentDigest = checkpointDigestOf(address(vault), parent);
        store.postCheckpoint(parent, signCheckpoint(address(vault), parent, KEY), pqSign(TEST_PQ_KEY, parentDigest));

        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 10, keccak256("root 11"));
        (c.hasParent, c.parentSeq, c.epoch, c.stamp) = (false, 9, 7, parent.stamp - TOLERANCE_MS - 1);
        bytes memory forged = signCheckpoint(address(vault), c, KEY + 1);
        vm.expectRevert(CheckpointStore.CheckpointNotExtended.selector);
        store.postCheckpoint(c, forged, "");
        c.seq = 11;
        vm.expectRevert(CheckpointStore.CheckpointParentMismatch.selector);
        store.postCheckpoint(c, forged, "");
        (c.hasParent, c.parentSeq) = (true, 10);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.EpochNotCurrent.selector, 7, 1));
        store.postCheckpoint(c, forged, "");
        c.epoch = 1;
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.StampOutOfBounds.selector, c.stamp, block.timestamp));
        store.postCheckpoint(c, forged, "");
        c.stamp = parent.stamp - 1;
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.StampBeforeParent.selector, c.stamp, parent.stamp));
        store.postCheckpoint(c, forged, "");
        c.stamp = parent.stamp;
        forged = signCheckpoint(address(vault), c, KEY + 1);
        vm.expectRevert(CheckpointStore.InvalidCheckpointSigner.selector);
        store.postCheckpoint(c, forged, "");
        bytes memory signature = signCheckpoint(address(vault), c, KEY);
        vm.expectRevert(CheckpointStore.InvalidPqSignature.selector);
        store.postCheckpoint(c, signature, "");
        store.postCheckpoint(c, signature, pqSign(TEST_PQ_KEY, checkpointDigestOf(address(vault), c)));
        assertEq(vault.latestSeq(), 11);
    }

    // ── What a checkpoint keeps ──

    function test_aCheckpointKeepsEveryFieldWithItsSignerAndTime() public {
        vm.warp(block.timestamp + 1 hours);
        assertEq(vault.lastCheckpointAt(), block.timestamp - 1 hours, "deployment time before the first");
        CheckpointStore.Checkpoint memory c = CheckpointStore.Checkpoint({
            seq: 42,
            root: keccak256("root"),
            hasParent: false,
            parentSeq: 0,
            parentRoot: 0,
            prefix: keccak256("prefix"),
            stamp: uint64(block.timestamp * 1000 - 1234),
            inputs: keccak256("inputs"),
            epoch: 1,
            turn: 19_000,
            position: 3,
            release: keccak256("release"),
            generation: 12,
            sealLink: keccak256("seal link"),
            points: keccak256("points")
        });
        bytes memory signature = signCheckpoint(address(vault), c, KEY);
        vm.expectEmit(address(store));
        emit CheckpointStore.CheckpointPosted(42, c.root, signature);
        store.postCheckpoint(c, signature, "");

        CheckpointStore.Stored memory kept = store.checkpointAt(42);
        assertEq(kept.root, c.root);
        assertEq(kept.prefix, c.prefix);
        assertEq(kept.inputs, c.inputs);
        assertEq(kept.sealLink, c.sealLink);
        assertEq(kept.points, c.points);
        assertEq(kept.release, c.release);
        assertEq(kept.signer, vm.addr(KEY));
        assertEq(kept.epoch, 1);
        assertEq(kept.position, 3);
        assertEq(kept.stamp, c.stamp);
        assertEq(kept.turn, 19_000);
        assertEq(kept.generation, 12);
        assertEq(kept.postedAt, block.timestamp);

        assertTrue(store.hasCheckpointAt(42));
        assertEq(store.checkpointRoots(42), c.root);
        assertEq(store.checkpointSignerAt(42), vm.addr(KEY));
        assertEq(store.checkpointEpochAt(42), 1);

        assertTrue(store.hasCheckpoint());
        assertEq(store.latestSeq(), 42);
        assertEq(store.latestRoot(), c.root);
        assertEq(store.lastCheckpointAt(), block.timestamp);
        assertTrue(vault.hasCheckpoint());
        assertEq(vault.latestSeq(), 42);
        assertEq(vault.latestRoot(), c.root);
        assertEq(vault.lastCheckpointAt(), block.timestamp);
    }

    function test_aSeqNeverPostedKeepsNothing() public {
        _post(vault, 5, keccak256("root 5"), KEY);
        CheckpointStore.Stored memory kept = store.checkpointAt(4);
        assertEq(kept.root, 0);
        assertEq(kept.signer, address(0));
        assertEq(kept.stamp, 0);
        assertEq(kept.postedAt, 0);
        assertFalse(store.hasCheckpointAt(4));
        assertEq(store.checkpointRoots(4), 0);
        assertEq(store.checkpointSignerAt(4), address(0));
        assertEq(store.checkpointEpochAt(4), 0);
        vm.expectRevert(CheckpointStore.UnknownCheckpoint.selector);
        store.paymentRoot(4, false);
    }

    /// @notice A later checkpoint moves the latest and the time of the last, and leaves the earlier one as kept.
    function test_aLaterCheckpointLeavesTheEarlierAsKept() public {
        postNextCheckpoint(vault, 5, keccak256("root 5"), KEY);
        uint256 first = block.timestamp;
        vm.warp(block.timestamp + 10 minutes);
        postNextCheckpoint(vault, 9, keccak256("root 9"), KEY);
        assertEq(store.checkpointAt(5).postedAt, first);
        assertEq(store.checkpointAt(9).postedAt, block.timestamp);
        assertEq(store.checkpointRoots(5), keccak256("root 5"));
        assertEq(vault.latestSeq(), 9);
        assertEq(vault.latestRoot(), keccak256("root 9"));
        assertEq(vault.lastCheckpointAt(), block.timestamp);
    }

    // ── The vault reads its roots from the store ──

    function test_theVaultsUnknownCheckpointIsTheStoresSelector() public pure {
        assertEq(Vault.UnknownCheckpoint.selector, CheckpointStore.UnknownCheckpoint.selector);
        assertEq(Vault.ExitActive.selector, CheckpointStore.ExitActive.selector);
        assertEq(Vault.InvalidPqSignature.selector, CheckpointStore.InvalidPqSignature.selector);
    }

    function test_claimRootReadsTheStore() public {
        vm.expectRevert(Vault.UnknownCheckpoint.selector);
        vault.claimRoot(5);
        _post(vault, 5, keccak256("root 5"), KEY);
        assertEq(vault.claimRoot(5), keccak256("root 5"));
        _govern(address(vault), abi.encodeCall(Vault.setSigner, (vm.addr(KEY + 1), TEST_PQ_KEY)));
        vm.expectRevert(Vault.InvalidSignerEpoch.selector);
        vault.claimRoot(5);
        _post(vault, 6, keccak256("root 6"), KEY + 1);
        assertEq(vault.claimRoot(6), keccak256("root 6"));
        vm.prank(multisig);
        vault.retireSigner();
        vm.expectRevert(Vault.NoSigner.selector);
        vault.claimRoot(6);
    }

    function test_withdrawProvesAgainstTheStoresRoot() public {
        Vault.Withdrawal memory withdrawal = _approval(1, 10e6);
        bytes memory signature = _sign(vault, withdrawal, KEY);
        bytes32 root = _root(withdrawal, new bytes32[](0));
        vm.expectRevert(Vault.UnknownCheckpoint.selector);
        vault.withdraw(withdrawal, 10, new bytes32[](0), signature, "");
        // A root holding the approval, at a seq before the one it was approved at.
        _post(vault, 5, root, KEY);
        vm.expectRevert(Vault.UnknownCheckpoint.selector);
        vault.withdraw(withdrawal, 5, new bytes32[](0), signature, "");
        _post(vault, 10, root, KEY);
        _post(vault, 11, keccak256("no approval"), KEY);
        vm.expectRevert(Vault.InvalidApprovalProof.selector);
        vault.withdraw(withdrawal, 11, new bytes32[](0), signature, "");
        vault.withdraw(withdrawal, 10, new bytes32[](0), signature, "");
        assertEq(usdc.balanceOf(trader), 10e6);
    }

    function test_claimDistributionProvesAgainstTheStoresRoot() public {
        bytes32 key = keccak256(abi.encodePacked(uint8(13), trader));
        bytes32 root = keccak256(abi.encodePacked(hex"00", key, keccak256(abi.encode(uint256(7e6)))));
        vm.expectRevert(Vault.UnknownCheckpoint.selector);
        vault.claimDistribution(trader, 7e6, 5, new bytes32[](0));
        _post(vault, 5, root, KEY);
        assertEq(vault.claimDistribution(trader, 7e6, 5, new bytes32[](0)), 7e6);
        assertEq(usdc.balanceOf(trader), 7e6);
    }

    /// @notice The exit falls due `exitPeriod` after the store's last checkpoint, and starts against its latest.
    function test_startExitReadsTheStoresLatest() public {
        postNextCheckpoint(vault, 5, keccak256("root 5"), KEY);
        vm.warp(block.timestamp + 1 days);
        postNextCheckpoint(vault, 6, keccak256("root 6"), KEY);
        uint256 dueAt = block.timestamp + EXIT_PERIOD;
        vm.warp(dueAt - 1);
        vm.expectRevert(abi.encodeWithSelector(Vault.ExitNotDue.selector, dueAt));
        _startExitWithNoTerms();
        vm.warp(dueAt);
        // With a checkpoint, the terms must prove against its root, which the latest's does not hold.
        vm.expectRevert(Vault.InvalidExitProof.selector);
        _startExitWithNoTerms();
    }

    /// @notice With no checkpoint ever posted, the exit falls due `exitPeriod` after deployment and starts against
    ///         no root.
    function test_startExitWithNoCheckpointNamesNoRoot() public {
        uint256 dueAt = block.timestamp + EXIT_PERIOD;
        vm.warp(dueAt);
        vm.expectEmit(address(vault));
        emit Vault.ExitStarted(0, bytes32(0), 0, 0, 0);
        _startExitWithNoTerms();
        assertEq(vault.exitStartedAt(), dueAt);
    }

    // ── Helpers ──

    function _deploy(uint64 tolerance) internal returns (Vault) {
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
            CheckpointStore.Terms(tolerance, CHALLENGE_WINDOW, YOUNG_CAP_BPS, YOUNG_FOR, NO_HOLDS, MAX_INTERVAL),
            new address[](0)
        );
    }

    function _deployWith(address blueprint) internal returns (Vault) {
        return new Vault(
            usdc,
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            blueprint,
            governance,
            multisig,
            Vault.ExitTimes(EXIT_PERIOD, CLAIM_WINDOW, STALE_AFTER),
            CheckpointStore.Terms(STAMP_TOLERANCE, CHALLENGE_WINDOW, YOUNG_CAP_BPS, YOUNG_FOR, NO_HOLDS, MAX_INTERVAL),
            new address[](0)
        );
    }

    function _nowMs() internal view returns (uint64) {
        return uint64(block.timestamp * 1000);
    }

    function _startExitWithNoTerms() internal {
        vault.startExit(ExitVerifier.ExitTerms(0, 0, 0, 0, 0, 0, new uint64[](0)), new bytes32[](0));
    }

    function _expectParentMismatch(CheckpointStore.Checkpoint memory c) internal {
        bytes memory signature = signCheckpoint(address(vault), c, KEY);
        vm.expectRevert(CheckpointStore.CheckpointParentMismatch.selector);
        store.postCheckpoint(c, signature, "");
    }

    function _expectStampOutOfBounds(CheckpointStore.Checkpoint memory c) internal {
        bytes memory signature = signCheckpoint(address(vault), c, KEY);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.StampOutOfBounds.selector, c.stamp, block.timestamp));
        store.postCheckpoint(c, signature, "");
        assertFalse(store.hasCheckpoint());
    }
}

/// @dev Other code behind the exit verifier's `vault()`, naming its deployer, as a modified verifier's blueprint would
/// carry.
contract ImpostorExitVerifier {
    address public vault = msg.sender;
}
