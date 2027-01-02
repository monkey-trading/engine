// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {PqVerifier} from "../src/PqVerifier.sol";
import {Vault} from "../src/Vault.sol";
import {WithdrawalTest} from "./helpers/WithdrawalTest.sol";
import {
    MalformedPqVerifier,
    MockPqVerifier,
    TEST_PQ_KEY,
    acceptingPqVerifier,
    encodingPqVerifier,
    pqSign,
    storePqVerifier
} from "./mocks/MockPqVerifier.sol";
import {nextCheckpoint, signCheckpoint, newVault} from "./helpers/CheckpointSigning.sol";

/// @notice Stands in for the operator registry, naming `schedule` as the one contract that may promote.
contract ScheduleOnlyRegistry {
    address public immutable schedule;

    constructor(address schedule_) {
        schedule = schedule_;
    }

    function rotationState() external pure returns (bool, bytes32, uint64, uint64) {
        return (false, 0, 0, 0);
    }
}

/// @notice The vault's hybrid signer: ECDSA first, then the ML-DSA half through `pqVerifier`, against each
///         signer epoch's pair, a promoted standby key's included. The tests run the vault under a verifier that
///         accepts every ML-DSA signature, and under one that rejects every ML-DSA signature. They also put an
///         address with no code, and stand-ins that reply with anything but the magic word, in the verifier's place.
contract VaultPqTest is WithdrawalTest {
    bytes32 internal constant NEXT_PQ_KEY = keccak256("next enclave ML-DSA-65 key");

    /// @notice A verifier that accepts every ML-DSA signature still lets no checkpoint or withdrawal through
    ///         on another key's ECDSA signature, or on none.
    function test_anAcceptingVerifierLetsNoBadEcdsaSignatureThrough() public {
        assertEq(address(vault.pqVerifier()), address(acceptingPqVerifier()));
        CheckpointStore store = vault.checkpointStore();
        CheckpointStore.Checkpoint memory checkpoint = checkpointAt(1);
        bytes memory wrong = signedBy(checkpoint, KEY + 1);
        vm.expectRevert(CheckpointStore.InvalidCheckpointSigner.selector);
        store.postCheckpoint(checkpoint, wrong, "accepted anyway");
        vm.expectRevert(abi.encodeWithSelector(ECDSA.ECDSAInvalidSignatureLength.selector, 0));
        store.postCheckpoint(checkpoint, "", "accepted anyway");

        Vault.Withdrawal memory withdrawal = _approval(1, 10e6);
        _postApproval(withdrawal);
        vm.expectRevert(Vault.InvalidWithdrawalSigner.selector);
        vault.withdraw(withdrawal, 10, new bytes32[](0), _sign(vault, withdrawal, KEY + 1), "accepted anyway");
        assertFalse(vault.usedNonces(trader, 1));
        vault.withdraw(withdrawal, 10, new bytes32[](0), _sign(vault, withdrawal, KEY), "accepted anyway");
        assertEq(usdc.balanceOf(trader), 10e6);
    }

    /// @notice A verifier that refuses every ML-DSA signature stops checkpoints and withdrawals signed by the
    ///         right ECDSA key, until the timelock points the vault at another.
    function test_aRefusingVerifierStopsCheckpointsUntilTheTimelockRepoints() public {
        Vault.Withdrawal memory withdrawal = _approval(1, 10e6);
        _postApproval(withdrawal);
        _govern(address(vault), abi.encodeCall(Vault.setPqVerifier, (refusing())));
        CheckpointStore store = vault.checkpointStore();
        CheckpointStore.Checkpoint memory checkpoint = checkpointAt(11);
        bytes memory signature = signedBy(checkpoint, KEY);
        vm.expectRevert(CheckpointStore.InvalidPqSignature.selector);
        store.postCheckpoint(checkpoint, signature, "");
        withdrawal.issuedAt = uint64(block.timestamp);
        withdrawal.expiresAt = uint64(block.timestamp + 1 days);
        bytes memory paid = _sign(vault, withdrawal, KEY);
        vm.expectRevert(Vault.InvalidPqSignature.selector);
        vault.withdraw(withdrawal, 10, new bytes32[](0), paid, "");

        PqVerifier repaired = acceptingPqVerifier();
        _govern(address(vault), abi.encodeCall(Vault.setPqVerifier, (repaired)));
        assertEq(address(vault.pqVerifier()), address(repaired));
        checkpoint = checkpointAt(11);
        store.postCheckpoint(checkpoint, signedBy(checkpoint, KEY), "");
        assertEq(vault.latestSeq(), 11);
        withdrawal.issuedAt = uint64(block.timestamp);
        withdrawal.expiresAt = uint64(block.timestamp + 1 days);
        vault.withdraw(withdrawal, 10, new bytes32[](0), _sign(vault, withdrawal, KEY), "");
        assertEq(usdc.balanceOf(trader), 10e6);
    }

    /// @notice Only one word holding the magic value accepts: an address with no code, a revert, no data, the
    ///         magic value in four bytes, followed by more, or with other bits set, a call that runs out of gas,
    ///         and the refusal word each stop the checkpoint. `setPqVerifier` refuses an address with no code, so
    ///         that case is written to the vault's storage directly.
    function test_anythingButTheMagicWordAtTheVerifiersSlotIsARefusal() public {
        address[8] memory slots = [
            makeAddr("an externally owned account"),
            address(new MalformedPqVerifier(0)),
            address(new MalformedPqVerifier(1)),
            address(new MalformedPqVerifier(2)),
            address(new MalformedPqVerifier(3)),
            address(new MalformedPqVerifier(4)),
            address(new MalformedPqVerifier(5)),
            address(refusing())
        ];
        CheckpointStore store = vault.checkpointStore();
        CheckpointStore.Checkpoint memory checkpoint = checkpointAt(1);
        bytes memory signature = signedBy(checkpoint, KEY);
        for (uint256 i = 0; i < slots.length; i++) {
            storePqVerifier(vault, slots[i]);
            assertEq(address(vault.pqVerifier()), slots[i]);
            vm.expectRevert(CheckpointStore.InvalidPqSignature.selector);
            // The store forwards all its gas, so a verifier that burns it is given a bounded call.
            store.postCheckpoint{gas: 5_000_000}(checkpoint, signature, "");
        }
        assertFalse(vault.hasCheckpoint());
    }

    /// @notice The vault checks ECDSA before it runs the ML-DSA check: under a verifier that refuses everything, a
    ///         checkpoint and a withdrawal signed by another key fail on their ECDSA half.
    function test_mlDsaNeverRunsBeforeEcdsa() public {
        Vault.Withdrawal memory withdrawal = _approval(1, 10e6);
        _postApproval(withdrawal);
        _govern(address(vault), abi.encodeCall(Vault.setPqVerifier, (refusing())));
        CheckpointStore store = vault.checkpointStore();
        CheckpointStore.Checkpoint memory checkpoint = checkpointAt(11);
        bytes memory wrong = signedBy(checkpoint, KEY + 1);
        vm.expectRevert(CheckpointStore.InvalidCheckpointSigner.selector);
        store.postCheckpoint(checkpoint, wrong, "");
        withdrawal.issuedAt = uint64(block.timestamp);
        withdrawal.expiresAt = uint64(block.timestamp + 1 days);
        bytes memory paid = _sign(vault, withdrawal, KEY + 1);
        vm.expectRevert(Vault.InvalidWithdrawalSigner.selector);
        vault.withdraw(withdrawal, 10, new bytes32[](0), paid, "");
    }

    /// @notice Neither the guardian, the timelock's proposer nor anyone else repoints the verifier; the
    ///         timelock does, to a contract with code, with an event naming both.
    function test_onlyTheTimelockRepointsTheVerifier() public {
        PqVerifier next = refusing();
        address[3] memory callers = [multisig, trader, vm.addr(KEY)];
        for (uint256 i = 0; i < callers.length; i++) {
            vm.prank(callers[i]);
            vm.expectRevert(Vault.UnauthorizedGovernance.selector);
            vault.setPqVerifier(next);
        }
        address[2] memory codeless = [address(0), makeAddr("no code")];
        for (uint256 i = 0; i < codeless.length; i++) {
            vm.prank(address(governance));
            vm.expectRevert(Vault.ZeroAddress.selector);
            vault.setPqVerifier(PqVerifier(codeless[i]));
        }
        vm.expectEmit(address(vault));
        emit Vault.PqVerifierChanged(address(vault.pqVerifier()), address(next));
        vm.prank(address(governance));
        vault.setPqVerifier(next);
        assertEq(address(vault.pqVerifier()), address(next));
    }

    function test_theVaultTakesThePair() public view {
        assertEq(vault.signerPqAtEpoch(1), TEST_PQ_KEY);
        assertEq(vault.checkpointSignerPq(), TEST_PQ_KEY);
    }

    function test_theVaultRefusesAZeroPqKey() public {
        PqVerifier accepting = acceptingPqVerifier();
        vm.expectRevert(Vault.NoPqKey.selector);
        newVault(usdc, vm.addr(KEY), 0, accepting, governance, multisig, EXIT_PERIOD, CLAIM_WINDOW, STALE_AFTER);
    }

    function test_theVaultRefusesAVerifierWithoutCode() public {
        PqVerifier codeless = PqVerifier(makeAddr("no code"));
        vm.expectRevert(Vault.ZeroAddress.selector);
        newVault(
            usdc, vm.addr(KEY), TEST_PQ_KEY, codeless, governance, multisig, EXIT_PERIOD, CLAIM_WINDOW, STALE_AFTER
        );
    }

    /// @notice `setSigner` installs a pair in a new epoch and refuses a zero PQ key id; each epoch keeps its own.
    function test_setSignerInstallsThePairAndRefusesAZeroPqKey() public {
        vm.prank(address(governance));
        vm.expectRevert(Vault.NoPqKey.selector);
        vault.setSigner(vm.addr(KEY + 1), 0);

        vm.expectEmit(address(vault));
        emit Vault.SignerChanged(vm.addr(KEY), vm.addr(KEY + 1), NEXT_PQ_KEY, 2);
        vm.prank(address(governance));
        vault.setSigner(vm.addr(KEY + 1), NEXT_PQ_KEY);
        assertEq(vault.signerPqAtEpoch(1), TEST_PQ_KEY);
        assertEq(vault.signerPqAtEpoch(2), NEXT_PQ_KEY);
        assertEq(vault.checkpointSignerPq(), NEXT_PQ_KEY);
        assertEq(vault.signerAtEpoch(2), vm.addr(KEY + 1));
    }

    /// @notice A promotion installs the standby key pair, so its epoch never accepts ECDSA alone: a promotion naming no
    ///         PQ key is refused, and the promoted epoch's checkpoints verify only under the pair's ML-DSA-65 key.
    function test_aPromotedEpochHoldsTheStandbyPairAndNeverAcceptsEcdsaAlone() public {
        address schedule = makeAddr("schedule");
        _govern(address(vault), abi.encodeCall(Vault.setRegistry, (address(new ScheduleOnlyRegistry(schedule)))));
        _govern(address(vault), abi.encodeCall(Vault.setPqVerifier, (encodingPqVerifier())));

        vm.prank(schedule);
        vm.expectRevert(Vault.NoPqKey.selector);
        vault.promoteSigner(vm.addr(KEY + 1), 0);

        vm.expectEmit(address(vault));
        emit Vault.SignerChanged(vm.addr(KEY), vm.addr(KEY + 1), NEXT_PQ_KEY, 2);
        vm.prank(schedule);
        vault.promoteSigner(vm.addr(KEY + 1), NEXT_PQ_KEY);
        assertEq(vault.signerPqAtEpoch(2), NEXT_PQ_KEY);
        assertEq(vault.checkpointSignerPq(), NEXT_PQ_KEY);

        CheckpointStore store = vault.checkpointStore();
        CheckpointStore.Checkpoint memory checkpoint = checkpointAt(1);
        bytes memory classical = signedBy(checkpoint, KEY + 1);
        bytes32 digest = store.checkpointDigest(checkpoint);
        bytes[3] memory refused = [bytes(""), pqSign(TEST_PQ_KEY, digest), pqSign(NEXT_PQ_KEY, ~digest)];
        for (uint256 i = 0; i < refused.length; ++i) {
            vm.expectRevert(CheckpointStore.InvalidPqSignature.selector);
            store.postCheckpoint(checkpoint, classical, refused[i]);
        }
        store.postCheckpoint(checkpoint, classical, pqSign(NEXT_PQ_KEY, digest));
        assertEq(vault.latestSeq(), 1, "a checkpoint under the promoted pair");
    }

    // ── Helpers ──

    function refusing() internal returns (PqVerifier) {
        return PqVerifier(address(new MockPqVerifier(0xffffffff)));
    }

    /// @notice The checkpoint at `seq` with root "root", extending the vault's latest now.
    function checkpointAt(uint64 seq) internal view returns (CheckpointStore.Checkpoint memory) {
        return nextCheckpoint(vault, seq, keccak256("root"));
    }

    /// @notice `key`'s ECDSA signature over `checkpoint`.
    function signedBy(CheckpointStore.Checkpoint memory checkpoint, uint256 key) internal view returns (bytes memory) {
        return signCheckpoint(address(vault), checkpoint, key);
    }
}
