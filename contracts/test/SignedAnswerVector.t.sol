// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {FaultProof} from "../src/FaultProof.sol";
import {IPqKeyStore, PqVerifier} from "../src/PqVerifier.sol";
import {Vault} from "../src/Vault.sol";
import {MlDsa65Harness} from "./helpers/MlDsa65Harness.sol";
import {GovernanceTest} from "./helpers/GovernanceTest.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {checkpointTerms} from "./helpers/CheckpointSigning.sol";
import {Vaults} from "./helpers/Vaults.sol";
import {BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";

/// `test/fixtures/signed-answer-v2.json` is the vector the trading server's signer and `FaultProof` share: a v2 signed
/// answer, a v2 stream frame at a chain point and one between chain points, each naming the epoch, seq, turn and
/// position of `test/fixtures/hybrid.json`'s checkpoint with a command prefix of its own, signed by that file's pair,
/// the answer and the point on both halves and the frame on ECDSA alone (`crates/node/src/api/signing_v2_tests.rs`
/// writes and checks it). This checks each digest against the contract's and strikes the vault's first epoch with
/// them through `FaultProof`, the pinned ML-DSA-65 verifier and the key store, under a vault that follows no registry,
/// so no proof names a member. An ECDSA or ML-DSA-65 half
/// swapped between artefacts or altered, an answer moved to another epoch of the same key and an answer presented as
/// a frame are refused. It records the gas of an answer's strike against the checkpoint from a cold start in
/// `snapshots/FaultProof.json`.
contract SignedAnswerVectorTest is MlDsa65Harness, GovernanceTest {
    PqVerifier internal pq;
    Vault internal target;
    CheckpointStore internal checkpoints;
    FaultProof internal faults;
    string internal vector;
    string internal hybrid;

    function setUp() public override {
        super.setUp();
        vm.warp(1_800_000_000);
        governance = _deployGovernance();
        pq = new PqVerifier(address(verifier), IPqKeyStore(address(keyStore)));
        vector = vm.readFile(string.concat(vm.projectRoot(), "/test/fixtures/signed-answer-v2.json"));
        hybrid = vm.readFile(string.concat(vm.projectRoot(), "/test/fixtures/hybrid.json"));
        vm.chainId(vm.parseJsonUint(vector, ".chainId"));
        assertEq(vm.parseJsonUint(hybrid, ".chainId"), block.chainid, "one chain");
        assertEq(vm.parseJsonAddress(hybrid, ".vault"), vm.parseJsonAddress(vector, ".vault"), "one vault");
        assertEq(vm.parseJsonAddress(hybrid, ".signer"), vm.parseJsonAddress(vector, ".signer"), "one signer");
        assertEq(vm.parseJsonBytes32(hybrid, ".pqKeyId"), vm.parseJsonBytes32(vector, ".pqKeyId"), "one PQ key");
        bytes32 keyId = keyStore.deploy(vm.parseJsonBytes(vector, ".pqPublicKey"));
        assertEq(keyId, vm.parseJsonBytes32(vector, ".pqKeyId"), "the key id is keccak256 of the key");
        address vaultAddress = vm.parseJsonAddress(vector, ".vault");
        // The fault proofs name the vault at the vector's address, which names them among its dispute contracts.
        faults = new FaultProof(Vault(vaultAddress), BOND_BURN_BPS);
        address[] memory disputes = new address[](1);
        disputes[0] = address(faults);
        vm.setNonce(vaultAddress, 1);
        deployCodeTo(
            "Vault.sol:Vault",
            abi.encode(
                new MockUSDC(),
                vm.parseJsonAddress(vector, ".signer"),
                keyId,
                pq,
                Vaults.exitVerifierBlueprint(),
                governance,
                multisig,
                Vault.ExitTimes(EXIT_PERIOD, CLAIM_WINDOW, STALE_AFTER),
                checkpointTerms(),
                disputes
            ),
            vaultAddress
        );
        target = Vault(vaultAddress);
        checkpoints = target.checkpointStore();
        assertEq(target.signerEpoch(), vm.parseJsonUint(vector, ".epoch"));
        assertTrue(target.isDisputeContract(address(faults)));
    }

    function test_eachDigestIsTheServers() public view {
        CheckpointStore.Checkpoint memory c = checkpointFields();
        assertEq(checkpoints.checkpointDigest(c), vm.parseJsonBytes32(hybrid, ".checkpoint.digest"));
        string[3] memory entries = [".answer", ".point", ".frame"];
        FaultProof.Kind[3] memory kinds = [FaultProof.Kind.Answer, FaultProof.Kind.Frame, FaultProof.Kind.Frame];
        uint256[3] memory pqLengths = [uint256(3309), 3309, 0];
        bytes32[3] memory prefixes;
        for (uint256 i; i < entries.length; ++i) {
            FaultProof.Artefact memory signed = artefact(kinds[i], entries[i]);
            assertEq(
                faults.answerDigest(kinds[i], signed.fields),
                vm.parseJsonBytes32(vector, string.concat(entries[i], ".digest")),
                "the contract's digest is the server's"
            );
            (uint64 epoch, uint64 turn, uint16 position, uint64 seq, bytes32 prefix,) =
                abi.decode(signed.fields, (uint64, uint64, uint16, uint64, bytes32, bytes32));
            assertEq(epoch, c.epoch);
            assertEq(seq, c.seq);
            assertEq(turn, c.turn);
            assertEq(position, c.position);
            assertTrue(prefix != c.prefix, "another history than the checkpoint's");
            assertEq(signed.signature.length, 65);
            assertEq(signed.pqSignature.length, pqLengths[i]);
            prefixes[i] = prefix;
        }
        assertTrue(prefixes[0] != prefixes[1] && prefixes[0] != prefixes[2] && prefixes[1] != prefixes[2]);
    }

    function test_anAnswerAgainstTheCheckpointStrikesOnBothHalves() public {
        FaultProof.Artefact memory answer = artefact(FaultProof.Kind.Answer, ".answer");
        FaultProof.Artefact memory checkpoint = checkpointArtefact();
        bytes memory good = answer.pqSignature;
        // A half altered, the point's or the checkpoint's is refused: neither ECDSA half binds the ML-DSA-65 half.
        bytes[3] memory refused =
            [flipped(good), artefact(FaultProof.Kind.Frame, ".point").pqSignature, checkpoint.pqSignature];
        for (uint256 i; i < refused.length; ++i) {
            answer.pqSignature = refused[i];
            vm.expectRevert(FaultProof.InvalidPqSignature.selector);
            faults.strike(answer, checkpoint, address(0));
        }
        answer.pqSignature = good;
        FaultProof.Artefact memory swapped = checkpointArtefact();
        swapped.pqSignature = good;
        vm.expectRevert(FaultProof.InvalidPqSignature.selector);
        faults.strike(answer, swapped, address(0));
        assertFalse(checkpoints.epochStruck(1));

        coolStack();
        vm.expectEmit(address(faults));
        emit FaultProof.EquivocationProven(
            1, 901, address(this), FaultProof.Kind.Answer, FaultProof.Kind.Checkpoint, true, address(0), address(0), 0
        );
        uint256 before = gasleft();
        faults.strike(answer, checkpoint, address(0));
        vm.snapshotValue("FaultProof", "strikeAnswerHybridCold", before - gasleft());
        assertTrue(checkpoints.epochStruck(1));
        assertEq(target.checkpointSigner(), address(0), "the strike retired the epoch in force");
    }

    function test_aPointAgainstTheAnswerStrikesOnBothHalves() public {
        FaultProof.Artefact memory point = artefact(FaultProof.Kind.Frame, ".point");
        FaultProof.Artefact memory answer = artefact(FaultProof.Kind.Answer, ".answer");
        bytes memory good = point.pqSignature;
        bytes[2] memory refused = [flipped(good), answer.pqSignature];
        for (uint256 i; i < refused.length; ++i) {
            point.pqSignature = refused[i];
            vm.expectRevert(FaultProof.InvalidPqSignature.selector);
            faults.strike(point, answer, address(0));
        }
        point.pqSignature = good;
        vm.expectEmit(address(faults));
        emit FaultProof.EquivocationProven(
            1, 901, address(this), FaultProof.Kind.Frame, FaultProof.Kind.Answer, true, address(0), address(0), 0
        );
        faults.strike(point, answer, address(0));
        assertTrue(checkpoints.epochStruck(1));
    }

    /// @notice A frame between chain points strikes on its ECDSA half alone; given the point's ML-DSA-65 half, which
    /// signs another frame, it is refused.
    function test_aFrameBetweenChainPointsStrikesOnItsEcdsaHalfAlone() public {
        FaultProof.Artefact memory frame = artefact(FaultProof.Kind.Frame, ".frame");
        FaultProof.Artefact memory checkpoint = checkpointArtefact();
        frame.pqSignature = artefact(FaultProof.Kind.Frame, ".point").pqSignature;
        vm.expectRevert(FaultProof.InvalidPqSignature.selector);
        faults.strike(frame, checkpoint, address(0));
        frame.pqSignature = "";
        vm.expectEmit(address(faults));
        emit FaultProof.EquivocationProven(
            1, 901, address(this), FaultProof.Kind.Frame, FaultProof.Kind.Checkpoint, false, address(0), address(0), 0
        );
        faults.strike(frame, checkpoint, address(0));
        assertTrue(checkpoints.epochStruck(1));
    }

    /// @notice An answer's ECDSA half signs its digest alone: with the point's ECDSA half, presented as a frame, or
    /// moved to a later epoch of the same key pair, it is refused.
    function test_anEcdsaHalfVerifiesOnlyAsSigned() public {
        FaultProof.Artefact memory checkpoint = checkpointArtefact();
        FaultProof.Artefact memory answer = artefact(FaultProof.Kind.Answer, ".answer");
        answer.signature = artefact(FaultProof.Kind.Frame, ".point").signature;
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faults.strike(answer, checkpoint, address(0));
        answer = artefact(FaultProof.Kind.Answer, ".answer");
        answer.kind = FaultProof.Kind.Frame;
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faults.strike(answer, checkpoint, address(0));
        // The timelock installs the same pair again, in epoch 2.
        (address signer, bytes32 keyId) = (target.checkpointSigner(), target.checkpointSignerPq());
        vm.prank(address(governance));
        target.setSigner(signer, keyId);
        assertEq(target.signerAtEpoch(2), target.signerAtEpoch(1));
        answer = artefact(FaultProof.Kind.Answer, ".answer");
        (, uint64 turn, uint16 position, uint64 seq, bytes32 prefix, bytes32 inner) =
            abi.decode(answer.fields, (uint64, uint64, uint16, uint64, bytes32, bytes32));
        FaultProof.Artefact memory moved = artefact(FaultProof.Kind.Answer, ".answer");
        moved.fields = abi.encode(uint64(2), turn, position, seq, prefix, inner);
        vm.expectRevert(FaultProof.InvalidSigner.selector);
        faults.strike(moved, checkpoint, address(0));
        faults.strike(answer, checkpoint, address(0));
        assertTrue(checkpoints.epochStruck(1));
    }

    // ── Helpers ──

    /// @notice The vector's entry `entry` as an artefact of `kind`.
    function artefact(FaultProof.Kind kind, string memory entry) internal view returns (FaultProof.Artefact memory) {
        bytes memory fields = abi.encode(
            uint64(vm.parseJsonUint(vector, string.concat(entry, ".epoch"))),
            uint64(vm.parseJsonUint(vector, string.concat(entry, ".turn"))),
            uint16(vm.parseJsonUint(vector, string.concat(entry, ".position"))),
            uint64(vm.parseJsonUint(vector, string.concat(entry, ".seq"))),
            vm.parseJsonBytes32(vector, string.concat(entry, ".prefix")),
            vm.parseJsonBytes32(vector, string.concat(entry, ".inner"))
        );
        return FaultProof.Artefact(
            kind,
            fields,
            vm.parseJsonBytes(vector, string.concat(entry, ".signature")),
            vm.parseJsonBytes(vector, string.concat(entry, ".pqSignature"))
        );
    }

    /// @notice `hybrid.json`'s checkpoint as an artefact, with both halves.
    function checkpointArtefact() internal view returns (FaultProof.Artefact memory) {
        return FaultProof.Artefact(
            FaultProof.Kind.Checkpoint,
            abi.encode(checkpointFields()),
            vm.parseJsonBytes(hybrid, ".checkpoint.signature"),
            vm.parseJsonBytes(hybrid, ".checkpoint.pqSignature")
        );
    }

    function checkpointFields() internal view returns (CheckpointStore.Checkpoint memory c) {
        c.seq = uint64(vm.parseJsonUint(hybrid, ".checkpoint.seq"));
        c.root = vm.parseJsonBytes32(hybrid, ".checkpoint.root");
        c.hasParent = vm.parseJsonBool(hybrid, ".checkpoint.hasParent");
        c.parentSeq = uint64(vm.parseJsonUint(hybrid, ".checkpoint.parentSeq"));
        c.parentRoot = vm.parseJsonBytes32(hybrid, ".checkpoint.parentRoot");
        c.prefix = vm.parseJsonBytes32(hybrid, ".checkpoint.prefix");
        c.stamp = uint64(vm.parseJsonUint(hybrid, ".checkpoint.stamp"));
        c.inputs = vm.parseJsonBytes32(hybrid, ".checkpoint.inputs");
        c.epoch = uint64(vm.parseJsonUint(hybrid, ".checkpoint.epoch"));
        c.turn = uint64(vm.parseJsonUint(hybrid, ".checkpoint.turn"));
        c.position = uint16(vm.parseJsonUint(hybrid, ".checkpoint.position"));
        c.release = vm.parseJsonBytes32(hybrid, ".checkpoint.release");
        c.generation = uint64(vm.parseJsonUint(hybrid, ".checkpoint.generation"));
        c.sealLink = vm.parseJsonBytes32(hybrid, ".checkpoint.sealLink");
        c.points = vm.parseJsonBytes32(hybrid, ".checkpoint.points");
    }

    function flipped(bytes memory signature) internal pure returns (bytes memory altered) {
        altered = bytes.concat(signature);
        altered[1000] ^= 0x01;
    }

    /// @notice Every account a strike reads, cold, as in a fresh transaction: the fault proofs, the vault, its store,
    ///         the verifier and the key's blob.
    function coolStack() internal {
        (address half0, address half1) = keyStore.halves(target.checkpointSignerPq());
        vm.cool(address(faults));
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
