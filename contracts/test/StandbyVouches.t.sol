// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {FaultProof} from "../src/FaultProof.sol";
import {StandbyCheck, StandbyVouch} from "../src/StandbyCheck.sol";
import {StrikeTest} from "./helpers/StrikeTest.sol";

/// A standby key keeps the vouches it rests on: each signer epoch that vouched for it, at most `KEPT_VOUCHES`, and a
/// root vouch from the vault's timelock. A strike leaves a key promotable while it keeps a root vouch or a vouch of an
/// epoch no strike marked. So a strike of the epoch in force still promotes a member at once, with no timelock call,
/// when the members' keys were also vouched for under an earlier epoch, or the timelock root-vouched them.
contract StandbyVouchesTest is StrikeTest {
    StandbyCheck internal check;

    function setUp() public override {
        super.setUp();
        check = schedule.standbyCheck();
    }

    // ── Strikes ──

    /// @notice Every member's key, vouched for under epoch 1 and again under epoch 2, stays promotable once epoch 2 is
    /// struck: the strike promotes a member at once, with no timelock call.
    function test_aStrikeOfTheEpochInForcePromotesAKeyAnEarlierEpochAlsoVouchedFor() public {
        _post(30, "past 30");
        vm.warp(block.timestamp + 1 hours);
        _lapse();
        schedule.promote();
        assertEq(vault.signerEpoch(), 2);
        address[4] memory members = [alice, bob, carol, dave];
        for (uint256 i; i < 4; ++i) {
            (address key,,,,) = schedule.standbyOf(members[i]);
            if (key != address(0)) _addVouch(members[i], _signerKey());
        }
        for (uint256 i; i < 4; ++i) {
            (address key,,,,) = schedule.standbyOf(members[i]);
            if (key == address(0)) continue;
            (, uint64[] memory epochs) = check.vouchesOf(key);
            assertEq(epochs.length, 2, "vouched for under epochs 1 and 2");
        }
        _strikeInForce();
        assertTrue(store.epochStruck(2));
        assertEq(vault.signerEpoch(), 3, "the strike promoted a member at once");
        assertTrue(vault.checkpointSigner() != address(0));
    }

    /// @notice A key vouched for only under the struck epoch stays excluded, while a key an earlier epoch also vouched
    /// for stays promotable.
    function test_aKeyVouchedForOnlyUnderTheStruckEpochIsExcluded() public {
        _post(30, "past 30");
        vm.warp(block.timestamp + 1 hours);
        _lapse();
        schedule.promote();
        address promoted = schedule.turnOf(turn).candidate;
        address[4] memory members = [alice, bob, carol, dave];
        (address fresh, address earlier) = (address(0), address(0));
        for (uint256 i; i < 4; ++i) {
            if (members[i] == promoted) continue;
            if (fresh == address(0)) fresh = members[i];
            else if (earlier == address(0)) earlier = members[i];
        }
        // `fresh` replaces its key with one epoch 2 alone vouches for; `earlier` keeps its epoch 1 key.
        _registerStandby(fresh);
        _strikeInForce();
        assertTrue(store.epochStruck(2));
        (address key,,,,) = schedule.standbyOf(fresh);
        assertTrue(check.excluded(key), "a key only the struck epoch vouched for");
        assertEq(schedule.promotable(fresh), address(0));
        (key,,,,) = schedule.standbyOf(earlier);
        if (key != address(0)) assertFalse(check.excluded(key), "a key epoch 1 vouched for");
    }

    /// @notice A strike of epoch 1 while every key rests only on epoch 1's vouches and a root vouch still promotes a
    /// member at once, with no timelock call after the strike.
    function test_aStrikeOfTheFirstEpochPromotesARootVouchedKey() public {
        address[4] memory members = [alice, bob, carol, dave];
        for (uint256 i; i < 4; ++i) {
            (address key,,,,) = schedule.standbyOf(members[i]);
            vm.prank(address(governance));
            check.rootVouch(key);
            (bool root, uint64[] memory epochs) = check.vouchesOf(key);
            assertTrue(root);
            assertEq(epochs.length, 1);
            assertEq(epochs[0], 1);
        }
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) =
            (_signed(_checkpoint(40, "root")), _v2(_headAt(40, keccak256("another prefix"))));
        faultProof.strike(a, b, address(0));
        assertTrue(store.epochStruck(1));
        assertEq(vault.signerEpoch(), 2, "the strike promoted a root-vouched member at once");
        assertTrue(vault.checkpointSigner() != address(0));
    }

    /// @notice Without a root vouch, the same strike leaves no key promotable.
    function test_aStrikeOfTheFirstEpochWithNoRootVouchPromotesNoOne() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) =
            (_signed(_checkpoint(40, "root")), _v2(_headAt(40, keccak256("another prefix"))));
        faultProof.strike(a, b, address(0));
        assertEq(vault.signerEpoch(), 1, "no promotion");
        assertEq(schedule.promotable(alice), address(0));
    }

    // ── Adding a vouch ──

    /// @notice Anyone may send a vouch for a promotable key, which the key then keeps.
    function test_anyoneMayAddAVouchForAPromotableKey() public {
        (address key,,,,) = schedule.standbyOf(bob);
        _mockEpoch(7);
        _addVouchFrom(bob, _signerKey(), makeAddr("anyone"));
        // Under the stand-in verifier: the vouch's reads and its two halves in the call. The pinned verifier adds about
        // 1.6M gas for the ML-DSA-65 half.
        assertLt(vm.lastCallGas().gasTotalUsed, 150_000);
        (bool root, uint64[] memory epochs) = check.vouchesOf(key);
        assertFalse(root);
        assertEq(epochs.length, 2);
        assertTrue(_holds(epochs, 1) && _holds(epochs, 7));
    }

    /// @notice A vouch is refused for a candidate with no promotable key, past its expiry, or by a key that may not vouch.
    function test_aVouchIsRefusedWithoutAPromotableKeyAnExpiryOrAVoucher() public {
        (address key,,,,) = schedule.standbyOf(bob);
        address stranger = makeAddr("stranger");
        Vouch memory vouch = _vouch(_signerKey(), stranger, key, bytes32(0), 2, uint64(block.timestamp + 1 days));
        vm.expectRevert(abi.encodeWithSelector(StandbyCheck.NotPromotable.selector, stranger));
        check.addVouch(stranger, 2, uint64(block.timestamp + 1 days), vouch.signature, vouch.pqSignature);

        bytes32 release = registry.candidateOf(bob).release;
        uint64 expired = uint64(block.timestamp - 1);
        vouch = _vouch(_signerKey(), bob, key, release, 2, expired);
        vm.expectRevert(abi.encodeWithSelector(StandbyCheck.VouchExpired.selector, expired));
        check.addVouch(bob, 2, expired, vouch.signature, vouch.pqSignature);

        uint256 outsider = uint256(keccak256("not a voucher"));
        address voucher = vm.addr(outsider);
        uint64 expiry = uint64(block.timestamp + 1 days);
        vouch = _vouch(outsider, bob, key, release, 2, expiry);
        vm.expectRevert(abi.encodeWithSelector(StandbyCheck.InvalidVouch.selector, voucher));
        check.addVouch(bob, 2, expiry, vouch.signature, vouch.pqSignature);
    }

    /// @notice A key excluded by a strike takes no further vouch.
    function test_anExcludedKeyTakesNoVouch() public {
        (FaultProof.Artefact memory a, FaultProof.Artefact memory b) =
            (_signed(_checkpoint(40, "root")), _v2(_headAt(40, keccak256("another prefix"))));
        faultProof.strike(a, b, address(0));
        (address key,,,,) = schedule.standbyOf(bob);
        assertTrue(check.excluded(key));
        bytes32 release = registry.candidateOf(bob).release;
        uint64 expiry = uint64(block.timestamp + 1 days);
        Vouch memory vouch = _vouch(privateKeyOf[key], bob, key, release, 2, expiry);
        vm.expectRevert(abi.encodeWithSelector(StandbyCheck.NotPromotable.selector, bob));
        check.addVouch(bob, 2, expiry, vouch.signature, vouch.pqSignature);
    }

    /// @notice A key a standby key vouched for keeps that key's unstruck epochs but not its root vouch, and a standby key
    /// that rests on its root vouch alone vouches for nothing.
    function test_aStandbyKeysVouchPassesOnItsUnstruckEpochsButNotItsRootVouch() public {
        (address bobKey,,,,) = schedule.standbyOf(bob);
        vm.prank(address(governance));
        check.rootVouch(bobKey);
        address carolKey = _freshStandbyKey();
        _registerStandby(carol, carolKey, privateKeyOf[bobKey]);
        (bool root, uint64[] memory epochs) = check.vouchesOf(carolKey);
        assertFalse(root, "no root vouch passes on");
        assertEq(epochs.length, 1);
        assertEq(epochs[0], 1);

        _mockStruck(1);
        assertFalse(check.excluded(bobKey), "bob's root vouch keeps it promotable");
        assertTrue(check.excluded(carolKey));
        address daveKey = _freshStandbyKey();
        uint64 expiry = uint64(block.timestamp + 1 days);
        Vouch memory vouch = _vouch(privateKeyOf[bobKey], dave, daveKey, registry.candidateOf(dave).release, 1, expiry);
        bytes32[2] memory codeHashes = _standInCodeHashes(daveKey);
        vm.expectRevert(abi.encodeWithSelector(StandbyCheck.NoVouchKept.selector, bobKey));
        vm.prank(dave);
        schedule.registerStandby(
            daveKey, _standbyPq(daveKey), codeHashes, 1, expiry, vouch.signature, vouch.pqSignature
        );
    }

    // ── Kept vouches ──

    /// @notice A key keeps at most `KEPT_VOUCHES` vouches: a later epoch takes the place of a struck one, then of the
    /// lowest, an earlier one takes no place in a full set, and the root vouch's place is never taken.
    function test_aKeyKeepsItsRootVouchAndItsLatestUnstruckEpochs() public {
        assertEq(check.KEPT_VOUCHES(), 4);
        (address key,,,,) = schedule.standbyOf(bob);
        vm.prank(address(governance));
        check.rootVouch(key);
        // Epoch 4 takes the place of epoch 1, the lowest.
        for (uint64 epoch = 2; epoch <= 4; ++epoch) {
            _mockEpoch(epoch);
            _addVouch(bob, _signerKey());
        }
        _expectKept(key, true, [uint64(2), 3, 4]);
        _mockEpoch(5);
        _addVouch(bob, _signerKey());
        _expectKept(key, true, [uint64(3), 4, 5]);
        // An earlier epoch than every kept one takes no place.
        _mockEpoch(1);
        _addVouch(bob, _signerKey());
        _expectKept(key, true, [uint64(3), 4, 5]);
        // A struck epoch's place goes first, whatever its epoch.
        _mockStruck(5);
        _mockEpoch(6);
        _addVouch(bob, _signerKey());
        _expectKept(key, true, [uint64(3), 4, 6]);
        // A second root vouch changes nothing.
        vm.prank(address(governance));
        check.rootVouch(key);
        _expectKept(key, true, [uint64(3), 4, 6]);
    }

    /// @notice A root vouch takes the place of the lowest epoch in a full set.
    function test_aRootVouchTakesAPlaceInAFullSet() public {
        (address key,,,,) = schedule.standbyOf(bob);
        for (uint64 epoch = 2; epoch <= 4; ++epoch) {
            _mockEpoch(epoch);
            _addVouch(bob, _signerKey());
        }
        (, uint64[] memory epochs) = check.vouchesOf(key);
        assertEq(epochs.length, 4);
        vm.prank(address(governance));
        check.rootVouch(key);
        _expectKept(key, true, [uint64(2), 3, 4]);
    }

    /// @notice A key that was the vault's signer is excluded, root vouch or not.
    function test_aKeyThatWasTheSignerIsExcludedWhateverItsVouches() public {
        (address key,,,,) = schedule.standbyOf(bob);
        vm.prank(address(governance));
        check.rootVouch(key);
        assertFalse(check.excluded(key));
        vm.mockCall(address(vault), abi.encodeWithSignature("wasSigner(address)", key), abi.encode(true));
        assertTrue(check.excluded(key));
        assertEq(schedule.promotable(bob), address(0));
    }

    // ── Access ──

    /// @notice Only the vault's timelock gives a root vouch, to any key but zero, which a key keeps once it registers;
    /// only the schedule registers through the check.
    function test_onlyTheTimelockRootVouchesAKeyAndOnlyTheScheduleRegisters() public {
        (address key,,,,) = schedule.standbyOf(bob);
        vm.expectRevert(StandbyCheck.OnlyTimelock.selector);
        check.rootVouch(key);
        vm.prank(address(governance));
        vm.expectRevert(abi.encodeWithSelector(StandbyCheck.InvalidStandbyKey.selector, address(0)));
        check.rootVouch(address(0));
        // A key the timelock root-vouched before its registration keeps the root vouch beside its registration's.
        address early = _freshStandbyKey();
        vm.prank(address(governance));
        check.rootVouch(early);
        _registerStandby(carol, early, _signerKey());
        (bool root, uint64[] memory epochs) = check.vouchesOf(early);
        assertTrue(root);
        assertEq(epochs.length, 1);
        assertEq(epochs[0], 1);
        vm.expectRevert(StandbyCheck.OnlySchedule.selector);
        check.check(_blankVouch(), "", "", "");
    }

    // ── Helpers ──

    /// @dev Strikes the epoch in force with a forged checkpoint beside the real one, as a strike's promotion test does.
    function _strikeInForce() internal {
        _beat();
        CheckpointStore.Checkpoint memory forged = _post(40, "forged 40");
        CheckpointStore.Checkpoint memory other = _checkpoint(40, "the real 40");
        faultProof.strike(_signed(forged), _signed(other), address(0));
    }

    /// @dev Adds `voucherKey`'s vouch for `candidate`'s standby key, sent by the test contract.
    function _addVouch(address candidate, uint256 voucherKey) internal {
        _addVouchFrom(candidate, voucherKey, address(this));
    }

    /// @dev Adds `voucherKey`'s vouch for `candidate`'s standby key, sent by `sender`.
    function _addVouchFrom(address candidate, uint256 voucherKey, address sender) internal {
        (address key,,,,) = schedule.standbyOf(candidate);
        uint64 expiry = uint64(block.timestamp + 1 days);
        Vouch memory vouch = _vouch(voucherKey, candidate, key, registry.candidateOf(candidate).release, 2, expiry);
        vm.prank(sender);
        check.addVouch(candidate, 2, expiry, vouch.signature, vouch.pqSignature);
    }

    /// @dev Has the vault report signer epoch `epoch` while its signer stays.
    function _mockEpoch(uint64 epoch) internal {
        vm.mockCall(address(vault), abi.encodeWithSignature("signerEpoch()"), abi.encode(epoch));
    }

    /// @dev Has the checkpoint store report signer epoch `epoch` struck.
    function _mockStruck(uint64 epoch) internal {
        vm.mockCall(address(store), abi.encodeWithSignature("epochStruck(uint64)", epoch), abi.encode(true));
    }

    /// @dev Requires `key` to keep a root vouch when `root`, and exactly the signer epochs `epochs`.
    function _expectKept(address key, bool root, uint64[3] memory epochs) internal view {
        (bool rooted, uint64[] memory kept) = check.vouchesOf(key);
        assertEq(rooted, root);
        assertEq(kept.length, 3);
        for (uint256 i; i < 3; ++i) {
            assertTrue(_holds(kept, epochs[i]), "a kept epoch");
        }
    }

    /// @dev Whether `epochs` holds `epoch`.
    function _holds(uint64[] memory epochs, uint64 epoch) internal pure returns (bool) {
        for (uint256 i; i < epochs.length; ++i) {
            if (epochs[i] == epoch) return true;
        }
        return false;
    }

    /// @dev A vouch with every field zero.
    function _blankVouch() internal pure returns (StandbyVouch memory) {
        return StandbyVouch(address(0), address(0), 0, 0, 0, 0, 0, 0);
    }
}
