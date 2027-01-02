// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {StandbyCheck} from "../src/StandbyCheck.sol";
import {StandbyLineage} from "../src/StandbyLineage.sol";
import {MAX_RUNTIME} from "./helpers/CodeLimits.sol";
import {StrikeTest} from "./helpers/StrikeTest.sol";

/// These tests check the standby check's lineage. It stores each standby key's vouch chain permanently. The chain lists
/// the standby keys that vouched for the key's registration, one after another, up to a key that the vault's signer
/// vouched for. Once a strike marks an epoch, the schedule promotes no key whose chain holds that epoch's signing key.
/// That holds whatever vouches the key holds. A key whose chain holds no such key stays promotable. A registration is
/// rejected when it would put more than `MAX_DEPTH` keys in a chain. Only the vault's signer adds a vouch to a key.
contract StandbyLineageTest is StrikeTest {
    StandbyCheck internal check;
    StandbyLineage internal lineage;

    function setUp() public override {
        super.setUp();
        check = schedule.standbyCheck();
        lineage = check.lineage();
    }

    // ── A strike of a key up the chain ──

    /// @notice The lower key sits two standby keys below a key that a promotion then makes the signer. A strike of the
    /// promoted key's epoch passes over the lower key. The lower key is passed over though it holds a vouch of an
    /// unstruck epoch, a vouch of the struck epoch and a root vouch. The strike promotes a member whose key's chain
    /// holds no struck key.
    function test_aKeyTwoHopsBelowAStruckSignerIsNotPromoted() public {
        _promotesNoKeyBelowTheStruckSigner(2);
    }

    /// @notice The same with the struck key four standby keys up the chain, the most a chain holds.
    function test_aKeyFourHopsBelowAStruckSignerIsNotPromoted() public {
        _promotesNoKeyBelowTheStruckSigner(lineage.MAX_DEPTH());
    }

    /// @notice A key is excluded when any key in its chain is struck, at each of the four places that a chain holds. A
    /// struck key outside the key's chain does not exclude the key. The test checks this with another member's key and
    /// with the key itself.
    function test_aStruckKeyAtAnyPlaceInTheChainStrikesTheKey() public {
        address key = _registerChain(carol, lineage.MAX_DEPTH());
        address[] memory chain = lineage.chainOf(key);
        assertEq(chain.length, 4);
        for (uint256 i; i < chain.length; ++i) {
            vm.mockCall(address(store), abi.encodeWithSignature("keyStruck(address)", chain[i]), abi.encode(true));
            assertTrue(lineage.struck(key), "a struck key in the chain");
            assertTrue(check.excluded(key));
            assertEq(schedule.promotable(carol), address(0));
            vm.clearMockedCalls();
        }
        assertFalse(lineage.struck(key));
        (address daveKey,,,,) = schedule.standbyOf(dave);
        vm.mockCall(address(store), abi.encodeWithSignature("keyStruck(address)", daveKey), abi.encode(true));
        vm.mockCall(address(store), abi.encodeWithSignature("keyStruck(address)", key), abi.encode(true));
        assertFalse(lineage.struck(key), "neither another member's key nor the key itself is in its chain");
        assertEq(schedule.promotable(carol), key);
    }

    // ── The chain as recorded ──

    /// @notice Each key's entry stays for good. A key that the vault's signer vouched for records the signer at depth 0.
    /// A key that a standby key vouched for records that key, at one more than that key's depth. Replacing a key in a
    /// chain leaves the chain as it was.
    function test_eachKeyRecordsItsVoucherAndDepthForGood() public {
        (address carolKey,,,,) = schedule.standbyOf(carol);
        (address voucher, uint8 depth) = lineage.linkOf(carolKey);
        assertEq(voucher, vault.signerAtEpoch(1), "the vault's signer vouched for the setup's keys");
        assertEq(depth, 0);
        assertEq(lineage.chainOf(carolKey).length, 0);

        address first = _registerChain(carol, 1);
        (voucher, depth) = lineage.linkOf(first);
        assertEq(voucher, carolKey);
        assertEq(depth, 1);
        address deep = _freshStandbyKey();
        _registerStandby(dave, deep, privateKeyOf[first]);
        (voucher, depth) = lineage.linkOf(deep);
        assertEq(voucher, first);
        assertEq(depth, 2);

        // Carol replaces the key in dave's chain, so the schedule no longer holds it; dave's key keeps its chain.
        _registerStandby(carol);
        (address replaced,,,,) = schedule.standbyOf(carol);
        assertTrue(replaced != first);
        address[] memory chain = lineage.chainOf(deep);
        assertEq(chain.length, 2);
        assertEq(chain[0], first);
        assertEq(chain[1], carolKey);
    }

    /// @notice A vouch that the vault's signer adds to a key, and a root vouch, leave the key's chain as its
    /// registration recorded it.
    function test_anAddedOrRootVouchChangesNoChain() public {
        address key = _registerChain(carol, 2);
        address[] memory before = lineage.chainOf(key);
        _addVouch(carol, _signerKey());
        vm.prank(address(governance));
        check.rootVouch(key);
        address[] memory afterwards = lineage.chainOf(key);
        assertEq(afterwards.length, before.length);
        for (uint256 i; i < before.length; ++i) {
            assertEq(afterwards[i], before[i]);
        }
    }

    // ── Added vouches ──

    /// @notice Only the vault's current signer adds a vouch. A promotable standby key's vouch is rejected with
    /// `InvalidVouch` before its ML-DSA-65 half is checked. That holds for a key that rests on its root vouch alone, and
    /// for a vouch whose ML-DSA-65 half is not the key's. The key that the vouch names keeps its vouches.
    function test_aStandbyKeyAddsNoVouch() public {
        // A verifier that checks each ML-DSA-65 half, so a bad half would be rejected with `InvalidPqVouch`.
        _checkPq();
        (address bobKey,,,,) = schedule.standbyOf(bob);
        (address carolKey,,,,) = schedule.standbyOf(carol);
        assertEq(schedule.promotable(bob), bobKey, "bob's key may vouch for a registration");
        (, uint64[] memory before) = check.vouchesOf(carolKey);
        uint64 expiry = uint64(block.timestamp + 1 days);
        Vouch memory vouch =
            _vouch(privateKeyOf[bobKey], carol, carolKey, registry.candidateOf(carol).release, 2, expiry);
        vm.expectRevert(abi.encodeWithSelector(StandbyCheck.InvalidVouch.selector, bobKey));
        check.addVouch(carol, 2, expiry, vouch.signature, vouch.pqSignature);
        vm.expectRevert(abi.encodeWithSelector(StandbyCheck.InvalidVouch.selector, bobKey));
        check.addVouch(carol, 2, expiry, vouch.signature, "not bob's ML-DSA-65 half");

        // Carol's key also rests on epoch 2. Once epoch 1 is struck, bob's key rests on its root vouch alone, and the
        // schedule still lists it as promotable. It adds no vouch, and the rejection names the voucher.
        vm.mockCall(address(vault), abi.encodeWithSignature("signerEpoch()"), abi.encode(uint64(2)));
        _addVouch(carol, _signerKey());
        vm.clearMockedCalls();
        (, before) = check.vouchesOf(carolKey);
        vm.prank(address(governance));
        check.rootVouch(bobKey);
        vm.mockCall(address(store), abi.encodeWithSignature("epochStruck(uint64)", uint64(1)), abi.encode(true));
        assertEq(schedule.promotable(carol), carolKey, "epoch 2 keeps carol's key promotable");
        assertEq(schedule.promotable(bob), bobKey, "the root vouch keeps bob's key promotable");
        vm.expectRevert(abi.encodeWithSelector(StandbyCheck.InvalidVouch.selector, bobKey));
        check.addVouch(carol, 2, expiry, vouch.signature, vouch.pqSignature);
        vm.clearMockedCalls();
        (, uint64[] memory afterwards) = check.vouchesOf(carolKey);
        assertEq(afterwards.length, before.length);
    }

    /// @notice A stolen standby key cannot pass its epochs, through a key it vouched for, to a key that the vault's
    /// signer registered. The thief's key below the stolen key is passed over. The key that the stolen key registered
    /// as the signer rests on the struck epoch alone, so the strike promotes neither of them.
    function test_aStolenKeysEpochsReachNoKeyOutsideItsChain() public {
        _post(30, "past 30");
        vm.warp(block.timestamp + 1 hours);
        (, address promoted) = _expectedPromotion();
        address stolen = schedule.promotable(promoted);
        (address below, address registered) = _twoOthers(promoted);
        // The stolen key, still a standby key, vouches for the registration of a key below it.
        address thiefKey = _freshStandbyKey();
        _registerStandby(below, thiefKey, privateKeyOf[stolen]);
        _lapse();
        schedule.promote();
        assertEq(vault.checkpointSigner(), stolen, "the stolen key is epoch 2's signer");
        // As the signer, it registers another key, which rests on epoch 2 alone.
        address signerKey = _freshStandbyKey();
        _registerStandby(registered, signerKey, privateKeyOf[stolen]);
        // The key below it cannot add its epoch 1 to that key.
        uint64 expiry = uint64(block.timestamp + 1 days);
        Vouch memory vouch =
            _vouch(privateKeyOf[thiefKey], registered, signerKey, registry.candidateOf(registered).release, 2, expiry);
        vm.expectRevert(abi.encodeWithSelector(StandbyCheck.InvalidVouch.selector, thiefKey));
        check.addVouch(registered, 2, expiry, vouch.signature, vouch.pqSignature);

        _strikeInForce();
        assertTrue(store.keyStruck(stolen));
        assertTrue(check.excluded(thiefKey), "below the stolen key");
        assertTrue(check.excluded(signerKey), "resting on the struck epoch alone");
        assertEq(schedule.promotable(below), address(0));
        assertEq(schedule.promotable(registered), address(0));
        assertEq(vault.signerEpoch(), 2, "no key qualified");
    }

    // ── The cap ──

    /// @notice A key at `MAX_DEPTH` vouches for no registration, and the rejection changes nothing. The vault's signer
    /// still vouches for a registration at depth 0.
    function test_aRegistrationPastTheCapIsRefused() public {
        assertEq(lineage.MAX_DEPTH(), 4, "the cap that the deployment's inputs record");
        address deepest = _registerChain(carol, lineage.MAX_DEPTH());
        (, uint8 depth) = lineage.linkOf(deepest);
        assertEq(depth, lineage.MAX_DEPTH());
        (address daveKey,,,,) = schedule.standbyOf(dave);
        address refused = _freshStandbyKey();
        uint64 expiry = uint64(block.timestamp + 1 days);
        Vouch memory vouch = _vouch(privateKeyOf[deepest], dave, refused, registry.candidateOf(dave).release, 1, expiry);
        (bytes32[2] memory codeHashes, bytes memory pq) = (_standInCodeHashes(refused), _standbyPq(refused));
        vm.prank(dave);
        vm.expectRevert(abi.encodeWithSelector(StandbyLineage.ChainTooDeep.selector, deepest));
        schedule.registerStandby(refused, pq, codeHashes, 1, expiry, vouch.signature, vouch.pqSignature);
        (address kept,,,,) = schedule.standbyOf(dave);
        assertEq(kept, daveKey, "dave's key stays");
        (address voucher,) = lineage.linkOf(refused);
        assertEq(voucher, address(0), "nothing recorded");

        // A key one short of the cap vouches for a key at the cap.
        address penultimate = lineage.chainOf(deepest)[0];
        (, depth) = lineage.linkOf(penultimate);
        assertEq(depth, lineage.MAX_DEPTH() - 1);

        address fresh = _freshStandbyKey();
        _registerStandby(dave, fresh, _signerKey());
        (, depth) = lineage.linkOf(fresh);
        assertEq(depth, 0);
    }

    // ── Access ──

    /// @notice Only the standby check that deployed the lineage records a voucher, and the lineage reads the vault's
    /// checkpoint store.
    function test_onlyTheCheckRecordsAVoucher() public {
        assertEq(lineage.check(), address(check));
        assertEq(address(lineage.store()), address(store));
        vm.expectRevert(StandbyLineage.OnlyCheck.selector);
        lineage.record(makeAddr("a key"), makeAddr("a voucher"), true);
        vm.prank(address(schedule));
        vm.expectRevert(StandbyLineage.OnlyCheck.selector);
        lineage.record(makeAddr("a key"), makeAddr("a voucher"), true);
    }

    /// @notice The check and its lineage each fit EIP-170's runtime limit. `ContractSizes.t.sol` holds their creation
    /// code, inside the schedule's initcode, to EIP-3860.
    function test_theCheckAndItsLineageFitEip170() public view {
        assertLe(address(check).code.length, MAX_RUNTIME, "the standby check");
        assertLe(address(lineage).code.length, MAX_RUNTIME, "the lineage");
    }

    // ── Helpers ──

    /// @dev Builds a chain of `hops` standby keys below the key the next promotion installs, promotes it, strikes its
    /// epoch and checks the strike's promotion. The chain's last key is one member's, and that member's key holds
    /// epoch 1, the struck epoch's vouch and a root vouch. A third member's key is vouched for by the operator's own
    /// standby key, whose chain holds no struck key, and the strike promotes that member.
    function _promotesNoKeyBelowTheStruckSigner(uint256 hops) internal {
        // Post a checkpoint and let it settle. The strike rejects only checkpoints that are not settled, so this
        // checkpoint stays in place for the promotion that the strike asks for.
        _post(30, "past 30");
        vm.warp(block.timestamp + 1 hours);
        (, address promoted) = _expectedPromotion();
        address signerKey = schedule.promotable(promoted);
        (address below, address clean) = _twoOthers(promoted);
        address first = _freshStandbyKey();
        _registerStandby(below, first, privateKeyOf[signerKey]);
        address key = hops == 1 ? first : _registerChain(below, hops - 1);
        address[] memory chain = lineage.chainOf(key);
        assertEq(chain.length, hops);
        assertEq(chain[hops - 1], signerKey, "the key the next promotion installs heads the chain");
        (address aliceKey,,,,) = schedule.standbyOf(alice);
        address cleanKey = _freshStandbyKey();
        _registerStandby(clean, cleanKey, privateKeyOf[aliceKey]);
        (, address stillPromoted) = _expectedPromotion();
        assertEq(stillPromoted, promoted);

        _lapse();
        schedule.promote();
        assertEq(vault.checkpointSigner(), signerKey, "epoch 2's signer heads the chain");
        _addVouch(below, _signerKey());
        vm.prank(address(governance));
        check.rootVouch(key);
        (bool root, uint64[] memory epochs) = check.vouchesOf(key);
        assertTrue(root);
        assertEq(epochs.length, 2, "epoch 1's, inherited along the chain, and epoch 2's");
        assertEq(schedule.promotable(below), key, "promotable until the strike");

        _strikeInForce();
        assertTrue(store.keyStruck(signerKey));
        assertTrue(lineage.struck(key));
        assertTrue(check.excluded(key), "past its unstruck epoch 1 and its root vouch");
        assertEq(schedule.promotable(below), address(0));
        assertFalse(lineage.struck(cleanKey));
        assertEq(vault.signerEpoch(), 3, "the strike promoted at once");
        assertEq(vault.checkpointSigner(), cleanKey, "the member whose key's chain holds no struck key");
        assertEq(schedule.turnOf(turn).candidate, clean);
    }

    /// @dev Returns the two members other than alice, who holds the turn, and `promoted`.
    function _twoOthers(address promoted) internal view returns (address first, address second) {
        address[3] memory others = [bob, carol, dave];
        for (uint256 i; i < 3; ++i) {
            if (others[i] == promoted) continue;
            if (first == address(0)) first = others[i];
            else second = others[i];
        }
    }

    /// @dev Strikes the epoch in force with a forged checkpoint beside the real one.
    function _strikeInForce() internal {
        _beat();
        CheckpointStore.Checkpoint memory forged = _post(40, "forged 40");
        CheckpointStore.Checkpoint memory other = _checkpoint(40, "the real 40");
        faultProof.strike(_signed(forged), _signed(other), address(0));
    }

    /// @dev Adds `voucherKey`'s vouch for `candidate`'s standby key.
    function _addVouch(address candidate, uint256 voucherKey) internal {
        (address key,,,,) = schedule.standbyOf(candidate);
        uint64 expiry = uint64(block.timestamp + 1 days);
        Vouch memory vouch = _vouch(voucherKey, candidate, key, registry.candidateOf(candidate).release, 2, expiry);
        check.addVouch(candidate, 2, expiry, vouch.signature, vouch.pqSignature);
    }
}
