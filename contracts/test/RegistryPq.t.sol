// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {OperatorRegistry} from "../src/OperatorRegistry.sol";
import {PqVerifier} from "../src/PqVerifier.sol";
import {RegistrationCheck} from "../src/RegistrationCheck.sol";
import {Vault} from "../src/Vault.sol";
import {RegistryTest, testPqKey} from "./helpers/RegistryTest.sol";
import {
    MalformedPqVerifier,
    MockPqVerifier,
    acceptingPqVerifier,
    encodingPqVerifier,
    pqSign,
    storePqVerifier
} from "./mocks/MockPqVerifier.sol";

/// @notice A candidate's admin key is a pair, its address and its ML-DSA-65 key, and both halves authorize its
/// registration over one digest that names the pair. The registry checks the ECDSA half first, then the ML-DSA-65
/// half through the verifier its vault names, and refuses an ML-DSA-65 key another candidate holds. An admin key
/// registers again only with the ML-DSA-65 key it was first registered with. The deployment's initial operator
/// requires an ML-DSA-65 key id that is not zero, and so does `installOperator`. `installOperator` emits
/// `OperatorInstalled` with the installed pair.
contract RegistryPqTest is RegistryTest {
    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");

    function setUp() public {
        _deployRegistry();
        _followVault();
        _govern(address(vault), abi.encodeCall(Vault.setPqVerifier, (encodingPqVerifier())));
        _stake(alice, MIN_BOND);
        _stake(bob, MIN_BOND);
    }

    function test_ARegistrationTakesBothHalvesOverADigestNamingThePair() public {
        (OperatorRegistry.Registration memory registration, bytes memory signature, bytes memory pqSignature) =
            _signed(alice);
        bytes32 pqKeyId = keccak256(registration.adminPqKey);
        assertEq(
            registry.registrationCheck().registrationDigest(alice, _key(alice), pqKeyId),
            _registrationDigest(registry, alice, _key(alice)),
            "the digest names the candidate, the address, the ML-DSA-65 key and the nonce"
        );
        vm.expectEmit(address(registry));
        emit OperatorRegistry.AdminPqKeyRegistered(alice, pqKeyId, registration.adminPqKey);
        vm.prank(alice);
        registry.register(registration, signature, pqSignature);
        assertEq(registry.candidateOf(alice).adminPqKeyId, pqKeyId);
        assertEq(registry.pqKeyHolder(pqKeyId), alice);
        assertEq(registry.authorizationNonce(_key(alice)), 1);
    }

    function test_TheEcdsaHalfAloneOrAnMlDsaHalfOverAnythingElseIsRefused() public {
        (OperatorRegistry.Registration memory registration, bytes memory signature,) = _signed(alice);
        bytes32 digest = _registrationDigest(registry, alice, _key(alice));
        bytes[3] memory halves = [
            bytes(""),
            pqSign(keccak256(testPqKey(bob)), digest),
            pqSign(keccak256(registration.adminPqKey), keccak256("another digest"))
        ];
        for (uint256 i = 0; i < halves.length; ++i) {
            vm.prank(alice);
            vm.expectRevert(OperatorRegistry.UnauthorizedAdminKey.selector);
            registry.register(registration, signature, halves[i]);
        }
        assertEq(registry.candidateOf(alice).adminKey, address(0));
    }

    function test_AnAuthorizationOfOneMlDsaKeyPairsWithNoOther() public {
        // Both halves of another pair under alice's address, the ECDSA half over the digest naming her own key.
        bytes memory signature = _authorization(alice);
        OperatorRegistry.Registration memory registration = _registration(_key(alice), MIN_BOND, 1);
        registration.adminPqKey = testPqKey(bob);
        bytes32 other = keccak256(registration.adminPqKey);
        bytes memory pqSignature = pqSign(other, _registrationDigest(registry, alice, _key(alice), other));
        vm.prank(alice);
        vm.expectRevert(OperatorRegistry.UnauthorizedAdminKey.selector);
        registry.register(registration, signature, pqSignature);
    }

    function test_AnAcceptingVerifierLetsNoBadEcdsaHalfThrough() public {
        _govern(address(vault), abi.encodeCall(Vault.setPqVerifier, (acceptingPqVerifier())));
        OperatorRegistry.Registration memory registration = _registration(_key(alice), MIN_BOND, 1);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(_adminKey(bob), _registrationDigest(registry, alice, _key(alice)));
        bytes[2] memory forged = [abi.encodePacked(r, s, v), bytes(hex"01")];
        for (uint256 i = 0; i < forged.length; ++i) {
            vm.prank(alice);
            vm.expectRevert(OperatorRegistry.UnauthorizedAdminKey.selector);
            registry.register(registration, forged[i], "");
        }
    }

    function test_AnythingButTheMagicWordAtTheVaultsVerifierIsARefusal() public {
        (OperatorRegistry.Registration memory registration, bytes memory signature, bytes memory pqSignature) =
            _signed(alice);
        address[8] memory slots = [
            makeAddr("an externally owned account"),
            address(new MalformedPqVerifier(0)),
            address(new MalformedPqVerifier(1)),
            address(new MalformedPqVerifier(2)),
            address(new MalformedPqVerifier(3)),
            address(new MalformedPqVerifier(4)),
            address(new MalformedPqVerifier(5)),
            address(new MockPqVerifier(0xffffffff))
        ];
        for (uint256 i = 0; i < slots.length; ++i) {
            storePqVerifier(vault, slots[i]);
            vm.prank(alice);
            vm.expectRevert(OperatorRegistry.UnauthorizedAdminKey.selector);
            // The check forwards all the gas left, so a verifier that burns it is given a bounded call.
            registry.register{gas: 5_000_000}(registration, signature, pqSignature);
        }
    }

    function test_ARepointOfTheVaultsVerifierMovesTheRegistrysCheck() public {
        (OperatorRegistry.Registration memory registration, bytes memory signature, bytes memory pqSignature) =
            _signed(alice);
        _govern(
            address(vault), abi.encodeCall(Vault.setPqVerifier, (PqVerifier(address(new MockPqVerifier(0xffffffff)))))
        );
        vm.prank(alice);
        vm.expectRevert(OperatorRegistry.UnauthorizedAdminKey.selector);
        registry.register(registration, signature, pqSignature);
        _govern(address(vault), abi.encodeCall(Vault.setPqVerifier, (encodingPqVerifier())));
        vm.prank(alice);
        registry.register(registration, signature, pqSignature);
        assertEq(registry.candidateOf(alice).adminPqKeyId, keccak256(registration.adminPqKey));
    }

    function test_AnMlDsaKeyAnotherCandidateHoldsIsRefusedUntilItLeaves() public {
        (OperatorRegistry.Registration memory registration, bytes memory signature, bytes memory pqSignature) =
            _signed(alice);
        vm.prank(alice);
        registry.register(registration, signature, pqSignature);

        // Bob's own address, paired with alice's ML-DSA-65 key, both halves over the digest naming that pair.
        bytes32 held = keccak256(registration.adminPqKey);
        OperatorRegistry.Registration memory shared = _registration(_key(bob), MIN_BOND, 2);
        shared.adminPqKey = registration.adminPqKey;
        bytes32 digest = _registrationDigest(registry, bob, _key(bob), held);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(_adminKey(bob), digest);
        bytes memory bobSignature = abi.encodePacked(r, s, v);
        vm.prank(bob);
        vm.expectRevert(abi.encodeWithSelector(OperatorRegistry.AdminPqKeyTaken.selector, alice));
        registry.register(shared, bobSignature, pqSign(held, digest));

        vm.prank(alice);
        registry.deregister();
        assertEq(registry.pqKeyHolder(held), address(0));
        digest = _registrationDigest(registry, bob, _key(bob), held);
        (v, r, s) = vm.sign(_adminKey(bob), digest);
        vm.prank(bob);
        registry.register(shared, abi.encodePacked(r, s, v), pqSign(held, digest));
        assertEq(registry.pqKeyHolder(held), bob);
    }

    function test_AnAdminKeyRegistersAgainOnlyWithItsFirstMlDsaKey() public {
        (OperatorRegistry.Registration memory registration, bytes memory signature, bytes memory pqSignature) =
            _signed(alice);
        vm.prank(alice);
        registry.register(registration, signature, pqSignature);
        bytes32 first = keccak256(registration.adminPqKey);
        assertEq(registry.pairedPqKeyId(_key(alice)), first);
        vm.prank(alice);
        registry.deregister();

        // Alice's admin key, free again, paired with another ML-DSA-65 key for bob: both halves sign, and the pair is
        // refused, so a rotation set that adopted alice's pair never draws the address under another key.
        OperatorRegistry.Registration memory repaired = _registration(_key(alice), MIN_BOND, 2);
        repaired.adminPqKey = testPqKey(_key(bob));
        bytes32 other = keccak256(repaired.adminPqKey);
        bytes32 digest = _registrationDigest(registry, bob, _key(alice), other);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(_adminKey(alice), digest);
        vm.prank(bob);
        vm.expectRevert(abi.encodeWithSelector(OperatorRegistry.AdminKeyPaired.selector, first));
        registry.register(repaired, abi.encodePacked(r, s, v), pqSign(other, digest));

        repaired.adminPqKey = registration.adminPqKey;
        digest = _registrationDigest(registry, bob, _key(alice), first);
        (v, r, s) = vm.sign(_adminKey(alice), digest);
        vm.prank(bob);
        registry.register(repaired, abi.encodePacked(r, s, v), pqSign(first, digest));
        assertEq(abi.encode(registry.keyHolder(_key(alice)), registry.pqKeyHolder(first)), abi.encode(bob, bob));
    }

    function test_ARegistrationWaitsForAVaultToFollow() public {
        _deployRegistry();
        _stake(alice, MIN_BOND);
        (OperatorRegistry.Registration memory registration, bytes memory signature, bytes memory pqSignature) =
            _signed(alice);
        vm.prank(alice);
        vm.expectRevert(RegistrationCheck.VaultNotSet.selector);
        registry.register(registration, signature, pqSignature);
    }

    function test_InstallOperatorTakesAPairWithAnMlDsaKey() public {
        vm.prank(address(governance));
        vm.expectRevert(OperatorRegistry.NoPqKey.selector);
        registry.installOperator(alice, _key(alice), bytes32(0), _digest(7), CONFIG);

        bytes32 pqKeyId = _pqKeyId(_key(alice));
        vm.expectEmit(address(registry));
        emit OperatorRegistry.OperatorInstalled(alice, _key(alice), _release(7), pqKeyId);
        vm.prank(address(governance));
        registry.installOperator(alice, _key(alice), pqKeyId, _digest(7), CONFIG);
        OperatorRegistry.Operator memory installed = registry.operatorInEffect();
        assertEq(abi.encode(installed.adminKey, installed.adminPqKeyId), abi.encode(_key(alice), pqKeyId));
        assertEq(registry.inputHashAt(1), _installRecordHash(alice, _key(alice), pqKeyId, _release(7)));
        assertEq(registry.namedOperator().adminPqKeyId, pqKeyId);
    }

    function test_TheDeploymentTakesAPairWithAnMlDsaKey() public {
        vm.expectRevert(OperatorRegistry.NoPqKey.selector);
        new OperatorRegistry(
            monkey,
            COOLDOWN,
            DISTRIBUTION_EPOCH,
            governance,
            OperatorRegistry.InitialOperator(deployerKey, bytes32(0), _digest(0), CONFIG),
            _parameters(),
            _minimums(),
            _maximums()
        );
    }

    // ── Helpers ──

    /// @dev `candidate`'s registration under its admin key pair, with both halves' authorization.
    function _signed(address candidate)
        internal
        view
        returns (OperatorRegistry.Registration memory, bytes memory, bytes memory)
    {
        return (_registration(_key(candidate), MIN_BOND, 1), _authorization(candidate), _pqAuthorization(candidate));
    }

    /// @dev The registry's running hash over a first record, an installation's, as `InputRecords` keeps it.
    function _installRecordHash(address candidate, address adminKey, bytes32 pqKeyId, bytes32 release)
        internal
        view
        returns (bytes32)
    {
        bytes memory record = abi.encodePacked(
            OperatorRegistry.OperatorInstalled.selector,
            block.number,
            block.timestamp,
            abi.encode(candidate, adminKey, release, pqKeyId)
        );
        return keccak256(abi.encodePacked(bytes32(0), keccak256(record)));
    }
}
