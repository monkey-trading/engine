// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {IPqKeyStore, PqVerifier} from "../src/PqVerifier.sol";
import {Vault} from "../src/Vault.sol";
import {MlDsa65Harness} from "./helpers/MlDsa65Harness.sol";
import {GovernanceTest} from "./helpers/GovernanceTest.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {CHALLENGE_WINDOW, checkpointPreimage, checkpointTerms} from "./helpers/CheckpointSigning.sol";
import {Vaults} from "./helpers/Vaults.sol";

/// `test/fixtures/hybrid.json` is the vector the node's hybrid signer and this vault share: the first
/// `engine.checkpoint.v3` checkpoint at `test/fixtures/withdrawal.json`'s root and that file's withdrawal, each signed
/// with both halves by the pair it names (`crates/node/src/tee/vault_vector_tests.rs` writes and checks it). This
/// posts the checkpoint through the vault's store and pays the withdrawal through the vault, both through the
/// pinned ML-DSA-65 verifier and the key store, refuses either half altered or swapped, and records the gas of
/// each from a cold start in `snapshots/Vault.json`.
contract HybridVectorTest is MlDsa65Harness, GovernanceTest {
    struct Signed {
        bytes32 digest;
        bytes signature;
        bytes pqSignature;
    }

    MockUSDC internal usdc;
    PqVerifier internal pq;
    Vault internal target;
    CheckpointStore internal checkpoints;
    string internal vector;
    string internal withdrawalVector;

    function setUp() public override {
        super.setUp();
        vm.warp(1_800_000_000);
        governance = _deployGovernance();
        usdc = new MockUSDC();
        pq = new PqVerifier(address(verifier), IPqKeyStore(address(keyStore)));
        vector = vm.readFile(string.concat(vm.projectRoot(), "/test/fixtures/hybrid.json"));
        withdrawalVector = vm.readFile(string.concat(vm.projectRoot(), "/test/fixtures/withdrawal.json"));
        vm.chainId(vm.parseJsonUint(vector, ".chainId"));
        bytes32 keyId = keyStore.deploy(vm.parseJsonBytes(vector, ".pqPublicKey"));
        assertEq(keyId, vm.parseJsonBytes32(vector, ".pqKeyId"), "the key id is keccak256 of the key");
        address signer = vm.parseJsonAddress(vector, ".signer");
        address at = vm.parseJsonAddress(vector, ".vault");
        // The constructor runs at the vector's address, so the vault's immutables and its store's agree, and from
        // the nonce a deployed contract starts at, so the store sits at the vault's CREATE nonce 2.
        vm.setNonce(at, 1);
        deployCodeTo(
            "Vault.sol:Vault",
            abi.encode(
                usdc,
                signer,
                keyId,
                pq,
                Vaults.exitVerifierBlueprint(),
                governance,
                multisig,
                Vault.ExitTimes(EXIT_PERIOD, CLAIM_WINDOW, STALE_AFTER),
                checkpointTerms(),
                new address[](0)
            ),
            at
        );
        target = Vault(at);
        checkpoints = target.checkpointStore();
        assertEq(address(checkpoints), vm.computeCreateAddress(at, 2));
        assertEq(address(checkpoints.vault()), at);
        assertEq(target.signerEpoch(), 1);
        assertEq(target.checkpointSignerPq(), keyId);
    }

    function test_aHybridCheckpointPostsOnlyWithBothHalves() public {
        Signed memory signedCheckpoint = signed(".checkpoint");
        CheckpointStore.Checkpoint memory checkpoint = checkpointFields();
        bytes memory preimage = checkpointPreimage(address(target), checkpoint);
        assertEq(preimage.length, 323);
        assertEq(keccak256(preimage), signedCheckpoint.digest, "the packed fields are the node's digest");
        assertEq(checkpoints.checkpointDigest(checkpoint), signedCheckpoint.digest, "the store's digest is the node's");
        Signed memory other = signed(".withdrawal");
        bytes[3] memory refused = [flipped(signedCheckpoint.pqSignature), bytes(""), other.pqSignature];
        for (uint256 i = 0; i < refused.length; i++) {
            vm.expectRevert(CheckpointStore.InvalidPqSignature.selector);
            checkpoints.postCheckpoint(checkpoint, signedCheckpoint.signature, refused[i]);
        }
        vm.expectRevert(CheckpointStore.InvalidCheckpointSigner.selector);
        checkpoints.postCheckpoint(checkpoint, other.signature, signedCheckpoint.pqSignature);

        coolStack();
        uint256 before = gasleft();
        checkpoints.postCheckpoint(checkpoint, signedCheckpoint.signature, signedCheckpoint.pqSignature);
        vm.snapshotValue("Vault", "postCheckpointHybridCold", before - gasleft());
        assertEq(target.latestSeq(), checkpoint.seq);
        assertEq(checkpoints.checkpointRoots(checkpoint.seq), checkpoint.root);
        assertEq(checkpoints.checkpointAt(checkpoint.seq).sealLink, checkpoint.sealLink);
    }

    /// @notice A relayer's gas limit too low for the ML-DSA check starves it, and the store refuses the checkpoint
    ///         as it refuses a bad signature, recording nothing; the same checkpoint posts with enough gas.
    function test_aStarvedVerificationIsRefused() public {
        Signed memory signedCheckpoint = signed(".checkpoint");
        CheckpointStore.Checkpoint memory checkpoint = checkpointFields();
        coolStack();
        vm.expectRevert(CheckpointStore.InvalidPqSignature.selector);
        checkpoints.postCheckpoint{gas: 1_000_000}(checkpoint, signedCheckpoint.signature, signedCheckpoint.pqSignature);
        assertFalse(target.hasCheckpoint());
        checkpoints.postCheckpoint(checkpoint, signedCheckpoint.signature, signedCheckpoint.pqSignature);
        assertEq(target.latestSeq(), checkpoint.seq);
    }

    function test_aHybridWithdrawalPaysOnlyWithBothHalves() public {
        Signed memory checkpoint = signed(".checkpoint");
        CheckpointStore.Checkpoint memory fields = checkpointFields();
        uint64 seq = fields.seq;
        checkpoints.postCheckpoint(fields, checkpoint.signature, checkpoint.pqSignature);
        Vault.Withdrawal memory withdrawal = withdrawalFields();
        bytes32[] memory siblings = abi.decode(vm.parseJson(withdrawalVector, ".siblings"), (bytes32[]));
        Signed memory paid = signed(".withdrawal");
        assertEq(target.withdrawalDigest(withdrawal), paid.digest, "the vault's digest is the node's");
        usdc.mint(address(target), withdrawal.amount);
        // Within the authorization's day, past the checkpoint's challenge window.
        vm.warp(withdrawal.issuedAt + CHALLENGE_WINDOW);

        bytes[3] memory refused = [flipped(paid.pqSignature), bytes(""), checkpoint.pqSignature];
        for (uint256 i = 0; i < refused.length; i++) {
            vm.expectRevert(Vault.InvalidPqSignature.selector);
            target.withdraw(withdrawal, seq, siblings, paid.signature, refused[i]);
        }
        coolStack();
        vm.cool(address(usdc));
        uint256 before = gasleft();
        target.withdraw(withdrawal, seq, siblings, paid.signature, paid.pqSignature);
        vm.snapshotValue("Vault", "withdrawHybridCold", before - gasleft());
        assertEq(usdc.balanceOf(withdrawal.account), withdrawal.amount);
        assertTrue(target.usedNonces(withdrawal.account, withdrawal.nonce));
    }

    // ── Helpers ──

    function signed(string memory entry) internal view returns (Signed memory) {
        return Signed({
            digest: vm.parseJsonBytes32(vector, string.concat(entry, ".digest")),
            signature: vm.parseJsonBytes(vector, string.concat(entry, ".signature")),
            pqSignature: vm.parseJsonBytes(vector, string.concat(entry, ".pqSignature"))
        });
    }

    /// @notice The vector's checkpoint: the first, at `withdrawal.json`'s root, stamped at the block's time and
    ///         signed under the first epoch.
    function checkpointFields() internal view returns (CheckpointStore.Checkpoint memory c) {
        c.seq = uint64(vm.parseJsonUint(vector, ".checkpoint.seq"));
        c.root = vm.parseJsonBytes32(vector, ".checkpoint.root");
        c.hasParent = vm.parseJsonBool(vector, ".checkpoint.hasParent");
        c.parentSeq = uint64(vm.parseJsonUint(vector, ".checkpoint.parentSeq"));
        c.parentRoot = vm.parseJsonBytes32(vector, ".checkpoint.parentRoot");
        c.prefix = vm.parseJsonBytes32(vector, ".checkpoint.prefix");
        c.stamp = uint64(vm.parseJsonUint(vector, ".checkpoint.stamp"));
        c.inputs = vm.parseJsonBytes32(vector, ".checkpoint.inputs");
        c.epoch = uint64(vm.parseJsonUint(vector, ".checkpoint.epoch"));
        c.turn = uint64(vm.parseJsonUint(vector, ".checkpoint.turn"));
        c.position = uint16(vm.parseJsonUint(vector, ".checkpoint.position"));
        c.release = vm.parseJsonBytes32(vector, ".checkpoint.release");
        c.generation = uint64(vm.parseJsonUint(vector, ".checkpoint.generation"));
        c.sealLink = vm.parseJsonBytes32(vector, ".checkpoint.sealLink");
        c.points = vm.parseJsonBytes32(vector, ".checkpoint.points");
        assertEq(c.root, vm.parseJsonBytes32(withdrawalVector, ".root"));
        assertFalse(c.hasParent);
        assertEq(uint256(c.stamp), block.timestamp * 1000, "stamped at the block's time");
        assertEq(c.epoch, 1);
    }

    function withdrawalFields() internal view returns (Vault.Withdrawal memory) {
        return Vault.Withdrawal({
            account: vm.parseJsonAddress(withdrawalVector, ".withdrawal.account"),
            amount: vm.parseJsonUint(withdrawalVector, ".withdrawal.amount"),
            nonce: uint64(vm.parseJsonUint(withdrawalVector, ".withdrawal.nonce")),
            approvedSeq: uint64(vm.parseJsonUint(withdrawalVector, ".withdrawal.approvedSeq")),
            signerEpoch: uint64(vm.parseJsonUint(withdrawalVector, ".withdrawal.signerEpoch")),
            issuedAt: uint64(vm.parseJsonUint(withdrawalVector, ".withdrawal.issuedAt")),
            expiresAt: uint64(vm.parseJsonUint(withdrawalVector, ".withdrawal.expiresAt"))
        });
    }

    function flipped(bytes memory signature) internal pure returns (bytes memory altered) {
        altered = bytes.concat(signature);
        altered[1000] ^= 0x01;
    }

    /// @notice Every account a verification reads, cold, as in a fresh transaction.
    function coolStack() internal {
        (address half0, address half1) = keyStore.halves(target.checkpointSignerPq());
        vm.cool(address(target));
        vm.cool(address(checkpoints));
        vm.cool(address(pq));
        vm.cool(address(keyStore));
        vm.cool(address(verifier));
        vm.cool(helper);
        vm.cool(half0);
        vm.cool(half1);
    }
}
