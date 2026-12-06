// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IPqKeyStore, PqVerifier} from "../src/PqVerifier.sol";
import {Vault} from "../src/Vault.sol";
import {MlDsa65Harness} from "./helpers/MlDsa65Harness.sol";
import {GovernanceTest} from "./helpers/GovernanceTest.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";

/// `test/fixtures/hybrid.json` is the vector the node's hybrid signer and this vault share: the first checkpoint
/// at `test/fixtures/withdrawal.json`'s root and that file's withdrawal, each signed with both halves by the
/// pair it names (`crates/node/src/tee/vault_vector_tests.rs` writes and checks it). This posts and pays them
/// through the vault, the pinned ML-DSA-65 verifier and the key store, refuses either half altered or swapped,
/// and records the gas of each from a cold start in `snapshots/Vault.json`.
contract HybridVectorTest is MlDsa65Harness, GovernanceTest {
    struct Signed {
        bytes32 digest;
        bytes signature;
        bytes pqSignature;
    }

    MockUSDC internal usdc;
    PqVerifier internal pq;
    Vault internal target;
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
        Vault template =
            new Vault(usdc, signer, keyId, pq, governance, multisig, EXIT_PERIOD, CLAIM_WINDOW, STALE_AFTER);
        vm.etch(at, address(template).code);
        target = Vault(at);
        // Etching runtime code omits constructor storage; seed the pair, its epoch and the verifier by governance.
        vm.startPrank(address(governance));
        target.setSigner(signer, keyId);
        target.setPqVerifier(pq);
        vm.stopPrank();
        assertEq(target.signerEpoch(), 1);
        assertEq(target.checkpointSignerPq(), keyId);
    }

    function test_aHybridCheckpointPostsOnlyWithBothHalves() public {
        Signed memory checkpoint = signed(".checkpoint");
        (uint64 seq, bytes32 root) = checkpointFields();
        assertEq(
            keccak256(
                abi.encodePacked(
                    "engine.checkpoint.v2",
                    uint64(block.chainid),
                    address(target),
                    seq,
                    root,
                    false,
                    uint64(0),
                    bytes32(0)
                )
            ),
            checkpoint.digest,
            "the vault's digest is the node's"
        );
        Signed memory other = signed(".withdrawal");
        bytes[3] memory refused = [flipped(checkpoint.pqSignature), bytes(""), other.pqSignature];
        for (uint256 i = 0; i < refused.length; i++) {
            vm.expectRevert(Vault.InvalidPqSignature.selector);
            target.postCheckpoint(seq, root, false, 0, 0, checkpoint.signature, refused[i]);
        }
        vm.expectRevert(Vault.InvalidCheckpointSigner.selector);
        target.postCheckpoint(seq, root, false, 0, 0, other.signature, checkpoint.pqSignature);

        coolStack();
        uint256 before = gasleft();
        target.postCheckpoint(seq, root, false, 0, 0, checkpoint.signature, checkpoint.pqSignature);
        vm.snapshotValue("Vault", "postCheckpointHybridCold", before - gasleft());
        assertEq(target.latestSeq(), seq);
        assertEq(target.checkpointRoots(seq), root);
    }

    /// @notice A relayer's gas limit too low for the ML-DSA check starves it, and the vault refuses the checkpoint
    ///         as it refuses a bad signature, recording nothing; the same checkpoint posts with enough gas.
    function test_aStarvedVerificationIsRefused() public {
        Signed memory checkpoint = signed(".checkpoint");
        (uint64 seq, bytes32 root) = checkpointFields();
        coolStack();
        vm.expectRevert(Vault.InvalidPqSignature.selector);
        target.postCheckpoint{gas: 1_000_000}(seq, root, false, 0, 0, checkpoint.signature, checkpoint.pqSignature);
        assertFalse(target.hasCheckpoint());
        target.postCheckpoint(seq, root, false, 0, 0, checkpoint.signature, checkpoint.pqSignature);
        assertEq(target.latestSeq(), seq);
    }

    function test_aHybridWithdrawalPaysOnlyWithBothHalves() public {
        Signed memory checkpoint = signed(".checkpoint");
        (uint64 seq, bytes32 root) = checkpointFields();
        target.postCheckpoint(seq, root, false, 0, 0, checkpoint.signature, checkpoint.pqSignature);
        Vault.Withdrawal memory withdrawal = withdrawalFields();
        bytes32[] memory siblings = abi.decode(vm.parseJson(withdrawalVector, ".siblings"), (bytes32[]));
        Signed memory paid = signed(".withdrawal");
        assertEq(target.withdrawalDigest(withdrawal), paid.digest, "the vault's digest is the node's");
        usdc.mint(address(target), withdrawal.amount);
        vm.warp(withdrawal.issuedAt);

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

    function checkpointFields() internal view returns (uint64 seq, bytes32 root) {
        seq = uint64(vm.parseJsonUint(vector, ".checkpoint.seq"));
        root = vm.parseJsonBytes32(vector, ".checkpoint.root");
        assertEq(root, vm.parseJsonBytes32(withdrawalVector, ".root"));
        assertFalse(vm.parseJsonBool(vector, ".checkpoint.hasParent"));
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
        vm.cool(address(pq));
        vm.cool(address(keyStore));
        vm.cool(address(verifier));
        vm.cool(helper);
        vm.cool(half0);
        vm.cool(half1);
    }
}
