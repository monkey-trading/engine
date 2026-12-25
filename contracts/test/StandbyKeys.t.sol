// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {OperatorRegistry} from "../src/OperatorRegistry.sol";
import {OperatorSchedule} from "../src/OperatorSchedule.sol";
import {StandbyVouch} from "../src/StandbyCheck.sol";
import {Vault} from "../src/Vault.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {RegistryTest} from "./helpers/RegistryTest.sol";
import {StandInKeyStore, TEST_PQ_KEY, pqSign, standInCodeHash, standInKeyStore} from "./mocks/MockPqVerifier.sol";

/// Standby keys: a pair registered with its blob, vouched by both halves of the vault's signer pair or another
/// member's promotable pair, what voids a key, the keys that never register, the registry refusing them as enclaves,
/// and a close leaving out a candidate without one.
contract StandbyKeysTest is LivenessTest {
    address internal voter = makeAddr("voter");

    function setUp() public {
        _deployLiveness();
    }

    function _signer() internal view returns (uint256) {
        return privateKeyOf[vault.checkpointSigner()];
    }

    function _register(address candidate, address key, uint64 nonce, uint64 expiry, Vouch memory vouch) internal {
        _sendStandby(candidate, key, nonce, expiry, vouch);
    }

    /// @dev `candidate`'s registration of `key` paired with the ML-DSA-65 key `pq`, with `vouch`, nonce 7, naming the
    /// stand-in code hashes of `key`'s own stand-in key.
    function _registerPair(address candidate, address key, bytes memory pq, Vouch memory vouch) internal {
        _registerHashes(candidate, key, pq, _standInCodeHashes(key), vouch);
    }

    /// @dev `candidate`'s registration of `key` paired with `pq`, naming `codeHashes`, with `vouch`, nonce 7.
    function _registerHashes(
        address candidate,
        address key,
        bytes memory pq,
        bytes32[2] memory codeHashes,
        Vouch memory vouch
    ) internal {
        vm.prank(candidate);
        schedule.registerStandby(key, pq, codeHashes, 7, _expiry(), vouch.signature, vouch.pqSignature);
    }

    /// @dev `voucher`'s vouch for `candidate`'s `key` on its current release, expiring in a day.
    function _vouchFor(uint256 voucher, address candidate, address key) internal view returns (Vouch memory) {
        return
            _vouch(
                voucher, candidate, key, registry.candidateOf(candidate).release, 7, uint64(block.timestamp + 1 days)
            );
    }

    function _expiry() internal view returns (uint64) {
        return uint64(block.timestamp + 1 days);
    }

    function _moveRelease(address candidate, uint256 seed_) internal {
        vm.prank(address(governance));
        registry.setReleaseApproval(candidate, _digest(seed_), CONFIG, true);
        vm.prank(candidate);
        registry.setRelease(_digest(seed_), CONFIG);
    }

    function test_ACandidateRegistersAStandbyKeyTheSignerVouchesFor() public {
        _candidate(alice, 30_000e18, 1);
        (address first,,,,) = schedule.standbyOf(alice);
        address key = _freshStandbyKey();
        Vouch memory vouch = _vouchFor(_signer(), alice, key);
        address signer = vault.checkpointSigner();
        bytes32 pqKeyId = keccak256(_standbyPq(key));
        vm.expectEmit(address(schedule));
        emit OperatorSchedule.StandbyRegistered(alice, key, _release(1), signer, pqKeyId, _standbyPq(key));
        _register(alice, key, 7, _expiry(), vouch);
        (address recorded, bytes32 recordedPq, bytes32 release, uint64 at,) = schedule.standbyOf(alice);
        assertEq(recorded, key);
        assertEq(recordedPq, pqKeyId);
        assertTrue(standInKeyStore().stored(pqKeyId), "the registration stored the key's blob");
        assertEq(release, _release(1));
        assertEq(at, block.timestamp);
        assertEq(schedule.standbyHolder(key), alice);
        assertEq(schedule.promotable(alice), key);
        // The replaced key is void, and stays registered to alice so it never registers again.
        assertEq(schedule.standbyHolder(first), alice);
        Vouch memory again = _vouchFor(_signer(), alice, first);
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.InvalidStandbyKey.selector, first));
        _register(alice, first, 7, _expiry(), again);
    }

    function test_TheVouchDigestBindsTheChainTheContractsAndTheRecord() public {
        _candidate(alice, 30_000e18, 1);
        address key = _freshStandbyKey();
        bytes32 pqKeyId = keccak256(_standbyPq(key));
        StandbyVouch memory vouched = StandbyVouch(
            alice, key, pqKeyId, standInCodeHash(pqKeyId, 0), standInCodeHash(pqKeyId, 1), _release(1), 7, 99
        );
        bytes32 digest = schedule.standbyCheck().vouchDigest(vouched);
        assertEq(digest, _vouchDigest(alice, key, _release(1), 7, 99));
        // Each half of the pair it names moves it: another ML-DSA-65 key, or either code hash.
        vouched.pqKeyId = keccak256("another ML-DSA-65 key");
        assertNotEq(schedule.standbyCheck().vouchDigest(vouched), digest);
        (vouched.pqKeyId, vouched.codeHash0) = (pqKeyId, keccak256("another half 0"));
        assertNotEq(schedule.standbyCheck().vouchDigest(vouched), digest);
        (vouched.codeHash0, vouched.codeHash1) = (standInCodeHash(pqKeyId, 0), keccak256("another half 1"));
        assertNotEq(schedule.standbyCheck().vouchDigest(vouched), digest);
    }

    /// The vouch names the standby key's ML-DSA-65 key: its ECDSA half, paired with another ML-DSA-65 key or a key of
    /// another length, recovers another voucher, and a key of another length that a vouch names is refused by the key
    /// store.
    function test_AVouchPairsTheKeyWithItsOwnMlDsaKeyAlone() public {
        _candidate(alice, 30_000e18, 1);
        address key = _freshStandbyKey();
        Vouch memory vouch = _vouchFor(_signer(), alice, key);
        bytes memory other = _standbyPq(_freshStandbyKey());
        vm.expectPartialRevert(OperatorSchedule.InvalidVouch.selector);
        _registerPair(alice, key, other, vouch);
        bytes memory long = bytes.concat(_standbyPq(key), hex"00");
        vm.expectPartialRevert(OperatorSchedule.InvalidVouch.selector);
        _registerPair(alice, key, long, vouch);
        bytes32 longId = keccak256(long);
        bytes32[2] memory longHashes = [standInCodeHash(longId, 0), standInCodeHash(longId, 1)];
        StandbyVouch memory overLong =
            StandbyVouch(alice, key, longId, longHashes[0], longHashes[1], _release(1), 7, _expiry());
        (uint8 v, bytes32 r, bytes32 sig) = vm.sign(_signer(), schedule.standbyCheck().vouchDigest(overLong));
        Vouch memory vouchedLong = Vouch(abi.encodePacked(r, sig, v), "");
        vm.expectRevert(StandInKeyStore.BadPublicKeyLength.selector);
        _registerHashes(alice, key, long, longHashes, vouchedLong);
        _registerPair(alice, key, _standbyPq(key), vouch);
        (, bytes32 recordedPq,,,) = schedule.standbyOf(alice);
        assertEq(recordedPq, keccak256(_standbyPq(key)));
    }

    /// The ML-DSA-65 half verifies under the voucher's own ML-DSA-65 key, after its ECDSA half: the vault's signer
    /// epoch's key, or a promotable standby key pair's. A missing or altered half, or one under another key, is
    /// refused.
    function test_AVouchsMlDsaHalfVerifiesUnderTheVouchersKey() public {
        _candidate(alice, 30_000e18, 1);
        _candidate(bob, 20_000e18, 2);
        _checkPq();
        address signer = vault.checkpointSigner();
        address key = _freshStandbyKey();
        Vouch memory vouch = _vouchFor(_signer(), alice, key);
        bytes32 digest = _vouchDigest(alice, key, _release(1), 7, _expiry());
        bytes[3] memory refused = [bytes(""), pqSign(keccak256("another key"), digest), pqSign(TEST_PQ_KEY, ~digest)];
        for (uint256 i = 0; i < refused.length; ++i) {
            vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.InvalidPqVouch.selector, signer));
            _register(alice, key, 7, _expiry(), Vouch(vouch.signature, refused[i]));
        }
        _register(alice, key, 7, _expiry(), vouch);
        assertEq(schedule.promotable(alice), key);

        // Bob's promotable pair vouches with its own ML-DSA-65 key, never the vault signer's.
        address bobs = schedule.promotable(bob);
        address fresh = _freshStandbyKey();
        RegistryTest._candidate(carol, 25_000e18, 3);
        Vouch memory byBob = _vouchFor(privateKeyOf[bobs], carol, fresh);
        bytes32 carolsDigest = _vouchDigest(carol, fresh, _release(3), 7, _expiry());
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.InvalidPqVouch.selector, bobs));
        _register(carol, fresh, 7, _expiry(), Vouch(byBob.signature, pqSign(TEST_PQ_KEY, carolsDigest)));
        _register(carol, fresh, 7, _expiry(), byBob);
        assertEq(schedule.promotable(carol), fresh);
    }

    /// The code hashes the call names are the vouched ones, and the key store must record them for the key: a call
    /// naming others than the vouch recovers another voucher, and a vouch over hashes the store does not record is
    /// refused once the blob is stored.
    function test_AVouchOverOtherBlobCodeHashesIsRefused() public {
        _candidate(alice, 30_000e18, 1);
        address key = _freshStandbyKey();
        bytes32 pqKeyId = keccak256(_standbyPq(key));
        bytes32[2] memory other = [keccak256("not half 0"), standInCodeHash(pqKeyId, 1)];
        Vouch memory overOwn = _vouchFor(_signer(), alice, key);
        vm.expectPartialRevert(OperatorSchedule.InvalidVouch.selector);
        _registerHashes(alice, key, _standbyPq(key), other, overOwn);

        StandbyVouch memory vouched = StandbyVouch(alice, key, pqKeyId, other[0], other[1], _release(1), 7, _expiry());
        (uint8 v, bytes32 r, bytes32 sig) = vm.sign(_signer(), schedule.standbyCheck().vouchDigest(vouched));
        Vouch memory overOther = Vouch(abi.encodePacked(r, sig, v), "");
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.BlobMismatch.selector, pqKeyId));
        _registerHashes(alice, key, _standbyPq(key), other, overOther);
    }

    /// Both halves of the vouch are checked before the key's blob is stored: a refused vouch never reaches the key
    /// store, which here refuses every deployment, and an accepted one does.
    function test_AVouchIsCheckedBeforeTheBlobIsStored() public {
        _candidate(alice, 30_000e18, 1);
        _checkPq();
        standInKeyStore().setRefusing(true);
        address key = _freshStandbyKey();
        Vouch memory vouch = _vouchFor(_signer(), alice, key);
        address signer = vault.checkpointSigner();
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.InvalidPqVouch.selector, signer));
        _register(alice, key, 7, _expiry(), Vouch(vouch.signature, ""));
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.InvalidVouch.selector, address(0)));
        _register(alice, key, 7, _expiry(), Vouch(new bytes(65), vouch.pqSignature));
        vm.expectRevert(StandInKeyStore.DeployRefused.selector);
        _register(alice, key, 7, _expiry(), vouch);
        standInKeyStore().setRefusing(false);
        _register(alice, key, 7, _expiry(), vouch);
        assertEq(schedule.promotable(alice), key);
    }

    function test_ASubstitutedKeyIsRefused() public {
        _candidate(alice, 30_000e18, 1);
        address vouched = _freshStandbyKey();
        address substitute = _freshStandbyKey();
        Vouch memory vouch = _vouchFor(_signer(), alice, vouched);
        vm.expectPartialRevert(OperatorSchedule.InvalidVouch.selector);
        _register(alice, substitute, 7, _expiry(), vouch);
        assertEq(schedule.standbyHolder(substitute), address(0));
    }

    function test_AReplayedVouchIsRefused() public {
        _candidate(alice, 30_000e18, 1);
        _candidate(bob, 20_000e18, 2);
        address key = _freshStandbyKey();
        Vouch memory vouch = _vouchFor(_signer(), alice, key);
        _register(alice, key, 7, _expiry(), vouch);
        // The same registration again, and by another candidate, finds the key taken.
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.InvalidStandbyKey.selector, key));
        _register(alice, key, 7, _expiry(), vouch);
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.InvalidStandbyKey.selector, key));
        _register(bob, key, 7, _expiry(), vouch);
        // Alice's vouch does not register a fresh key for bob, nor one under another nonce or expiry.
        address fresh = _freshStandbyKey();
        Vouch memory forAlice = _vouchFor(_signer(), alice, fresh);
        vm.expectPartialRevert(OperatorSchedule.InvalidVouch.selector);
        _register(bob, fresh, 7, _expiry(), forAlice);
        vm.expectPartialRevert(OperatorSchedule.InvalidVouch.selector);
        _register(alice, fresh, 8, _expiry(), forAlice);
        vm.expectPartialRevert(OperatorSchedule.InvalidVouch.selector);
        _register(alice, fresh, 7, _expiry() + 1, forAlice);
    }

    function test_AnExpiredVouchIsRefused() public {
        _candidate(alice, 30_000e18, 1);
        address key = _freshStandbyKey();
        uint64 expiry = uint64(block.timestamp - 1);
        Vouch memory expired = _vouch(_signer(), alice, key, _release(1), 7, expiry);
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.VouchExpired.selector, expiry));
        _register(alice, key, 7, expiry, expired);
        Vouch memory lastSecond = _vouch(_signer(), alice, key, _release(1), 7, uint64(block.timestamp));
        _register(alice, key, 7, uint64(block.timestamp), lastSecond);
        assertEq(schedule.promotable(alice), key);
    }

    function test_AMalformedVouchIsRefused() public {
        _candidate(alice, 30_000e18, 1);
        address key = _freshStandbyKey();
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.InvalidVouch.selector, address(0)));
        _register(alice, key, 7, _expiry(), Vouch(new bytes(65), ""));
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.InvalidVouch.selector, address(0)));
        _register(alice, key, 7, _expiry(), Vouch(hex"1234", ""));
    }

    /// The vault's signer drops alice's registration; bob's promotable standby key vouches for it.
    function test_ARegistrationTheIncumbentDropsCarriesAnotherMembersVouch() public {
        _candidate(alice, 30_000e18, 1);
        _candidate(bob, 20_000e18, 2);
        address bobs = schedule.promotable(bob);
        address key = _freshStandbyKey();
        Vouch memory vouch = _vouchFor(privateKeyOf[bobs], alice, key);
        vm.expectEmit(address(schedule));
        emit OperatorSchedule.StandbyRegistered(
            alice, key, _release(1), bobs, keccak256(_standbyPq(key)), _standbyPq(key)
        );
        _register(alice, key, 7, _expiry(), vouch);
        assertEq(schedule.promotable(alice), key);
    }

    function test_AVouchFromAVoidedKeyIsRefused() public {
        _candidate(alice, 30_000e18, 1);
        _candidate(bob, 20_000e18, 2);
        _candidate(carol, 25_000e18, 3);
        _candidate(dave, 10_000e18, 4);
        address replaced = schedule.promotable(alice);
        _registerStandby(alice);
        address moved = schedule.promotable(bob);
        _moveRelease(bob, 20);
        address withdrawn = schedule.promotable(carol);
        vm.prank(address(governance));
        registry.setReleaseApproval(carol, _digest(3), CONFIG, false);

        address[3] memory voided = [replaced, moved, withdrawn];
        for (uint256 i = 0; i < 3; ++i) {
            address key = _freshStandbyKey();
            Vouch memory vouch = _vouchFor(privateKeyOf[voided[i]], dave, key);
            vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.InvalidVouch.selector, voided[i]));
            _register(dave, key, 7, _expiry(), vouch);
        }
        assertEq(schedule.promotable(bob), address(0));
        assertEq(schedule.promotable(carol), address(0));
    }

    /// A promotion consumes the record: the key vouches only while it is the vault's signer.
    function test_AConsumedKeyVouchesOnlyAsTheSigner() public {
        _startTurn();
        _lapse();
        schedule.promote();
        address promoted = schedule.turnOf(turn).candidate;
        address consumed = vault.checkpointSigner();
        assertEq(schedule.promotable(promoted), address(0));
        address key = _freshStandbyKey();
        _register(alice, key, 7, _expiry(), _vouchFor(privateKeyOf[consumed], alice, key));
        assertEq(schedule.promotable(alice), key);

        // The timelock installs the promoted member's registered enclave; the consumed key is no
        // longer the signer and vouches for nothing.
        _govern(address(vault), abi.encodeCall(Vault.setSigner, (registry.operatorEnclave(), TEST_PQ_KEY)));
        key = _freshStandbyKey();
        Vouch memory vouch = _vouchFor(privateKeyOf[consumed], alice, key);
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.InvalidVouch.selector, consumed));
        _register(alice, key, 7, _expiry(), vouch);
    }

    function test_AReleaseMoveOrAWithdrawnApprovalVoidsTheKey() public {
        _candidate(alice, 30_000e18, 1);
        _candidate(bob, 20_000e18, 2);
        address key = schedule.promotable(alice);
        _moveRelease(alice, 30);
        assertEq(schedule.promotable(alice), address(0));
        // The key's release approved again does not revive it for a candidate running another.
        vm.prank(address(governance));
        registry.setReleaseApproval(alice, _digest(1), CONFIG, true);
        assertEq(schedule.promotable(alice), address(0));
        (address recorded,, bytes32 release,,) = schedule.standbyOf(alice);
        assertEq(recorded, key, "the record stays, void");
        assertEq(release, _release(1));
        address fresh = _registerStandby(alice);
        assertEq(schedule.promotable(alice), fresh);

        address bobs = schedule.promotable(bob);
        vm.prank(address(governance));
        registry.setReleaseApproval(bob, _digest(2), CONFIG, false);
        assertEq(schedule.promotable(bob), address(0));
        vm.prank(address(governance));
        registry.setReleaseApproval(bob, _digest(2), CONFIG, true);
        assertEq(schedule.promotable(bob), bobs, "approved again, the same release's key serves again");
    }

    function test_AReusedKeyIsRefused() public {
        _candidate(alice, 30_000e18, 1);
        _candidate(bob, 20_000e18, 2);
        address alices = schedule.promotable(alice);
        address enclave = vault.checkpointSigner();
        address[3] memory refused = [alices, enclave, address(0)];
        for (uint256 i = 0; i < 3; ++i) {
            Vouch memory vouch = _vouchFor(_signer(), bob, refused[i]);
            vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.InvalidStandbyKey.selector, refused[i]));
            _register(bob, refused[i], 7, _expiry(), vouch);
        }
        // A key that was the signer once never registers, after the signer moves on too.
        uint256 nextSecret = uint256(keccak256("next signer"));
        address next = vm.addr(nextSecret);
        privateKeyOf[next] = nextSecret;
        _govern(address(vault), abi.encodeCall(Vault.setSigner, (next, TEST_PQ_KEY)));
        Vouch memory late = _vouchFor(_signer(), bob, enclave);
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.InvalidStandbyKey.selector, enclave));
        _register(bob, enclave, 7, _expiry(), late);
    }

    /// A candidate sets an enclave address first and registers it as its standby key after, which
    /// the registry cannot refuse; once the timelock installs it as the signer it is no longer
    /// promotable.
    function test_AKeyThatBecameTheSignerIsNotPromotable() public {
        _candidate(alice, 30_000e18, 1);
        address key = _freshStandbyKey();
        vm.prank(alice);
        registry.setEnclave(key);
        _register(alice, key, 7, _expiry(), _vouchFor(_signer(), alice, key));
        assertEq(schedule.promotable(alice), key);
        _govern(address(vault), abi.encodeCall(Vault.setSigner, (key, TEST_PQ_KEY)));
        assertTrue(vault.wasSigner(key));
        assertEq(schedule.promotable(alice), address(0));
    }

    function test_RegisterAndSetEnclaveRefuseAStandbyKey() public {
        _candidate(alice, 30_000e18, 1);
        _candidate(bob, 20_000e18, 2);
        address key = schedule.promotable(alice);
        vm.expectRevert(abi.encodeWithSelector(OperatorRegistry.EnclaveIsStandbyKey.selector, key));
        vm.prank(alice);
        registry.setEnclave(key);
        vm.expectRevert(abi.encodeWithSelector(OperatorRegistry.EnclaveIsStandbyKey.selector, key));
        vm.prank(bob);
        registry.setEnclave(key);

        _stake(dave, 10_000e18);
        OperatorRegistry.Registration memory registration = _registration(_key(dave), MIN_BOND, 4);
        registration.enclave = key;
        bytes memory authorization = _authorization(dave);
        vm.expectRevert(abi.encodeWithSelector(OperatorRegistry.EnclaveIsStandbyKey.selector, key));
        vm.prank(dave);
        registry.register(registration, authorization, "");
    }

    function test_AnUnregisteredOrUnapprovedCandidateCannotRegisterAKey() public {
        address key = _freshStandbyKey();
        Vouch memory vouch = _vouch(_signer(), dave, key, bytes32(0), 7, _expiry());
        vm.expectRevert(OperatorSchedule.NotRegistered.selector);
        _register(dave, key, 7, _expiry(), vouch);

        _stake(dave, 10_000e18);
        bytes memory authorization = _authorization(dave);
        vm.prank(dave);
        registry.register(_registration(_key(dave), MIN_BOND, 4), authorization, "");
        vouch = _vouchFor(_signer(), dave, key);
        vm.expectRevert(abi.encodeWithSelector(OperatorSchedule.ReleaseNotApproved.selector, _release(4)));
        _register(dave, key, 7, _expiry(), vouch);
    }

    /// Carol has no standby key at the close, so the set leaves her out, and her votes do not count
    /// toward the quorum.
    function test_ACandidateWithoutAPromotableKeyIsLeftOutAtAClose() public {
        _candidate(alice, 30_000e18, 1);
        _candidate(bob, 20_000e18, 2);
        RegistryTest._candidate(carol, 25_000e18, 3);
        _delegate(alice, alice);
        _delegate(bob, bob);
        _delegate(carol, carol);
        // 175k for dave, listed with no standby key either: alice's and bob's 50k of the 250k of votes for
        // listed candidates meet the 20% quorum.
        RegistryTest._candidate(dave, MIN_BOND, 9);
        _stake(voter, 175_000e18);
        _delegate(voter, dave);
        _setRotation(true);
        (uint64 epochLength,,,,,,) = registry.parameters();
        assertGe(block.timestamp, uint256(registry.openEpochStart()) + epochLength, "the open epoch has ended");
        address[] memory members = new address[](2);
        address[] memory keys = new address[](2);
        uint256[] memory weights = new uint256[](2);
        (members[0], members[1], keys[0], keys[1]) = (alice, bob, _key(alice), _key(bob));
        (weights[0], weights[1]) = (30_000e18, 20_000e18);
        uint64 epoch = registry.openEpoch() + uint64((block.timestamp - registry.openEpochStart()) / epochLength) - 1;
        vm.expectEmit(address(schedule));
        emit OperatorSchedule.RotationSetAdopted(
            1, epoch, uint64(block.timestamp + 7 days + FINALITY_MARGIN), true, members, keys, _pqKeyIds(keys), weights
        );
        registry.closeEpoch();

        // With a key registered, the next close adopts her.
        _registerStandby(carol);
        _closeNext();
        (,, address[] memory adopted,) = schedule.setOf(2);
        assertEq(adopted.length, 3);
        assertEq(adopted[2], carol);
    }

    /// Alice's and bob's votes would make the quorum with carol's, which has no standby key: carol's do
    /// not count, so the close falls short and adopts nothing while no set was adopted before it.
    function test_TheVotesOfACandidateWithoutAPromotableKeyDoNotMakeTheQuorum() public {
        _candidate(alice, 30_000e18, 1);
        _candidate(bob, 20_000e18, 2);
        RegistryTest._candidate(carol, 25_000e18, 3);
        _delegate(alice, alice);
        _delegate(bob, bob);
        _delegate(carol, carol);
        // 225k for dave, listed with no standby key either: 75k of the 300k of votes for listed candidates
        // would meet the 20% quorum, 50k does not.
        RegistryTest._candidate(dave, MIN_BOND, 9);
        _stake(voter, 225_000e18);
        _delegate(voter, dave);
        _setRotation(true);
        _closeNext();
        assertEq(schedule.setCount(), 0, "no quorum and no set to carry");

        _registerStandby(carol);
        _closeNext();
        (,, address[] memory adopted,) = schedule.setOf(1);
        assertEq(adopted.length, 3, "with her key, her votes make the quorum");
    }
}
