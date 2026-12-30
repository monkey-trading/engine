// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {FaultProof} from "../src/FaultProof.sol";
import {LogHeads, hybridHeadDigest} from "../src/LogHeads.sol";
import {OperatorSchedule} from "../src/OperatorSchedule.sol";
import {IPqKeyStore, PqVerifier} from "../src/PqVerifier.sol";
import {Vault} from "../src/Vault.sol";
import {MlDsa65Harness} from "./helpers/MlDsa65Harness.sol";
import {GovernanceTest} from "./helpers/GovernanceTest.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {checkpointTerms} from "./helpers/CheckpointSigning.sol";
import {Vaults} from "./helpers/Vaults.sol";
import {BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";

/// @notice Stands in for the schedule the vector's heads bind: turn 20765 names `CANDIDATE` at position 0 in
///         generation 9 on release 0x…72, under a 60 s heartbeat with a 30 s tolerance, from a boundary before the
///         heads were signed.
contract VectorSchedule {
    address internal constant CANDIDATE = address(0xCA11D1DA7E);
    uint64 internal constant TURN = 20_765;
    /// @dev 2026-11-13, before every head the vector signs.
    uint64 internal constant BOUNDARY = 1_794_000_000;

    LogHeads public logHeads;

    function setLogHeads(LogHeads logHeads_) external {
        logHeads = logHeads_;
    }

    function liveness() external pure returns (uint64, uint64, uint16, uint16) {
        return (60, 30, 5, 200);
    }

    function turnAt(uint64) external pure returns (uint64, OperatorSchedule.Turn memory turn) {
        (turn.candidate, turn.generation) = (CANDIDATE, 9);
        return (TURN, turn);
    }

    function registryTurn() external pure returns (uint64) {
        return TURN;
    }

    function boundary(uint64) external pure returns (uint64) {
        return BOUNDARY;
    }

    function revisionOf(uint64, uint16, uint256) external pure returns (address, OperatorSchedule.Revision memory) {
        return (CANDIDATE, OperatorSchedule.Revision(bytes32(uint256(0x72)), 9));
    }
}

/// @notice Stands in for the registry: it names `schedule`, and, once `nameTurn` runs, release 0x…72 in generation 9
///         for the operator in effect.
contract VectorRegistry {
    VectorSchedule public immutable schedule;
    uint64 internal generation;

    constructor(VectorSchedule schedule_) {
        schedule = schedule_;
    }

    function nameTurn() external {
        generation = 9;
    }

    function rotationState() external view returns (bool, bytes32, uint64, uint64) {
        return (generation != 0, generation == 0 ? bytes32(0) : bytes32(uint256(0x72)), generation, 0);
    }
}

/// `test/fixtures/log-heads-hybrid.json` is the vector the node's hybrid signer and these contracts share: a v1 head,
/// a v2 head latching a turn's assignment, an ordinary v2 head after it, and a v2 head naming another link at the
/// latching head's seq, each signed with both halves by `hybrid.json`'s pair
/// (`crates/node/src/log_heads/tests/vector.rs` writes and checks it). This posts, verifies and proves them through
/// `LogHeads`, `FaultProof`, the pinned ML-DSA-65 verifier and the key store, behind a stand-in registry and schedule.
/// A head paired with another half than the one its ECDSA half binds is refused at its ECDSA half; a half altered,
/// missing or swapped that a forger of the ECDSA key (the vector's key, 0x1234) binds is refused by the pinned
/// verifier wherever the ML-DSA half is checked. It records the gas of each from a cold start in
/// `snapshots/LogHeads.json`.
contract LogHeadsHybridVectorTest is MlDsa65Harness, GovernanceTest {
    /// @dev The vector's ECDSA key, which the tests also sign with as a forger of it alone would.
    uint256 internal constant KEY = 0x1234;

    struct Signed {
        bytes32 digest;
        bytes signature;
        bytes pqSignature;
    }

    PqVerifier internal pq;
    Vault internal target;
    VectorRegistry internal registry;
    VectorSchedule internal schedule;
    LogHeads internal heads;
    FaultProof internal faults;
    string internal vector;

    function setUp() public override {
        super.setUp();
        vm.warp(1_794_123_000);
        governance = _deployGovernance();
        pq = new PqVerifier(address(verifier), IPqKeyStore(address(keyStore)));
        vector = vm.readFile(string.concat(vm.projectRoot(), "/test/fixtures/log-heads-hybrid.json"));
        vm.chainId(vm.parseJsonUint(vector, ".chainId"));
        bytes32 keyId = keyStore.deploy(vm.parseJsonBytes(vector, ".pqPublicKey"));
        assertEq(keyId, vm.parseJsonBytes32(vector, ".pqKeyId"), "the key id is keccak256 of the key");
        address signer = vm.parseJsonAddress(vector, ".signer");
        Vault template = Vaults.deploy(
            new MockUSDC(),
            signer,
            keyId,
            pq,
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            checkpointTerms(),
            new address[](0)
        );
        vm.etch(vm.parseJsonAddress(vector, ".vault"), address(template).code);
        target = Vault(vm.parseJsonAddress(vector, ".vault"));
        schedule = new VectorSchedule();
        registry = new VectorRegistry(schedule);
        // Etching runtime code omits constructor storage; seed the pair, its epoch, the verifier and the registry.
        vm.startPrank(address(governance));
        target.setSigner(signer, keyId);
        target.setPqVerifier(pq);
        target.setRegistry(address(registry));
        vm.stopPrank();
        assertEq(target.signerEpoch(), vm.parseJsonUint(vector, ".epoch"));
        heads = new LogHeads(target);
        schedule.setLogHeads(heads);
        faults = new FaultProof(target, BOND_BURN_BPS);
    }

    function test_aV1HeadsMlDsaHalfIsBoundAndVerifiesOnlyAsSigned() public {
        Signed memory v1 = signed(".v1");
        (uint64 seq, bytes32 link) =
            (uint64(vm.parseJsonUint(vector, ".v1.seq")), vm.parseJsonBytes32(vector, ".v1.link"));
        bytes memory altered = flipped(v1.pqSignature);
        // The enclave's ECDSA half binds its own half: with another, the head is refused.
        vm.expectRevert(LogHeads.InvalidSigner.selector);
        heads.post(seq, link, 0, 0, v1.signature, altered);
        // A forger of the ECDSA key binds the altered half itself: the head lands, which moves only the heartbeat,
        // and the pinned verifier never verifies it.
        heads.post(seq, link, 0, 0, forged(v1.digest, altered), altered);
        (bytes32 digest,) = heads.pqCommitments(1);
        assertEq(digest, v1.digest, "the contract's digest is the node's");
        vm.expectRevert(LogHeads.InvalidPqSignature.selector);
        heads.verifyHead(1, altered);
    }

    function test_aV1HeadsPostedHalfVerifiesWhenSubmitted() public {
        postV1();
        Signed memory v1 = signed(".v1");
        coolStack();
        uint256 before = gasleft();
        heads.verifyHead(1, v1.pqSignature);
        vm.snapshotValue("LogHeads", "verifyHeadHybridCold", before - gasleft());
        (uint64 verified,,,,) = heads.verifiedHeads(1);
        assertEq(verified, vm.parseJsonUint(vector, ".v1.seq"));
    }

    function test_aLatchingHeadPostsOnlyWithBothHalves() public {
        postV1();
        registry.nameTurn();
        LogHeads.HeadV2 memory head = headV2(".latching");
        Signed memory latching = signed(".latching");
        vm.warp(head.signedAt / 1000);
        bytes[3] memory refused = [flipped(latching.pqSignature), bytes(""), signed(".ordinary").pqSignature];
        for (uint256 i = 0; i < refused.length; i++) {
            // The enclave's ECDSA half binds its own half; a forger's binds the refused one, which fails the verifier.
            vm.expectRevert(LogHeads.InvalidSigner.selector);
            heads.postV2(head, latching.signature, refused[i]);
            bytes memory bound = forged(latching.digest, refused[i]);
            vm.expectRevert(LogHeads.InvalidPqSignature.selector);
            heads.postV2(head, bound, refused[i]);
        }
        coolStack();
        uint256 before = gasleft();
        heads.postV2(head, latching.signature, latching.pqSignature);
        vm.snapshotValue("LogHeads", "postV2LatchingHybridCold", before - gasleft());
        (bytes32 digest,) = heads.pqCommitments(1);
        assertEq(digest, latching.digest, "the contract's digest is the node's");
        assertTrue(heads.boundUnder(head.turn, head.position, 1));
        (uint64 verified,,,,) = heads.verifiedHeads(1);
        assertEq(verified, head.seq);
    }

    /// @notice A relayer's gas limit too low for the ML-DSA check starves it, and the latching head is refused as a
    ///         bad signature is, recording nothing; the same head posts with enough gas.
    function test_aStarvedVerificationIsRefused() public {
        postV1();
        registry.nameTurn();
        LogHeads.HeadV2 memory head = headV2(".latching");
        Signed memory latching = signed(".latching");
        vm.warp(head.signedAt / 1000);
        coolStack();
        vm.expectRevert(LogHeads.InvalidPqSignature.selector);
        heads.postV2{gas: 1_000_000}(head, latching.signature, latching.pqSignature);
        assertFalse(heads.boundUnder(head.turn, head.position, 1));
        heads.postV2(head, latching.signature, latching.pqSignature);
        assertTrue(heads.boundUnder(head.turn, head.position, 1));
    }

    function test_anOrdinaryHeadPostsOnItsEcdsaHalfAndVerifiesWhenSubmitted() public {
        postLatching();
        LogHeads.HeadV2 memory head = headV2(".ordinary");
        Signed memory ordinary = signed(".ordinary");
        vm.warp(head.signedAt / 1000);
        coolStack();
        uint256 before = gasleft();
        heads.postV2(head, ordinary.signature, ordinary.pqSignature);
        vm.snapshotValue("LogHeads", "postV2OrdinaryCold", before - gasleft());
        (uint64 verified,,,,) = heads.verifiedHeads(1);
        assertEq(verified, uint64(vm.parseJsonUint(vector, ".latching.seq")), "posted unverified");
        heads.verifyHead(1, ordinary.pqSignature);
        (verified,,,,) = heads.verifiedHeads(1);
        assertEq(verified, head.seq);
    }

    function test_aFaultIsProvenOnlyWithBothHalvesOfBothHeads() public {
        postLatching();
        Signed memory latching = signed(".latching");
        Signed memory conflicting = signed(".conflicting");
        FaultProof.Evidence memory a = FaultProof.Evidence(headV2(".latching"), latching.signature, "", 0);
        FaultProof.Evidence memory b = FaultProof.Evidence(headV2(".conflicting"), conflicting.signature, "", 0);
        bytes[3] memory refused = [flipped(conflicting.pqSignature), bytes(""), latching.pqSignature];
        a.pqSignature = latching.pqSignature;
        for (uint256 i = 0; i < refused.length; i++) {
            (b.signature, b.pqSignature) = (conflicting.signature, refused[i]);
            vm.expectRevert(FaultProof.InvalidSigner.selector);
            faults.prove(1, a, b);
            b.signature = forged(conflicting.digest, refused[i]);
            vm.expectRevert(FaultProof.InvalidPqSignature.selector);
            faults.prove(1, a, b);
        }
        (b.signature, b.pqSignature) = (conflicting.signature, conflicting.pqSignature);
        coolStack();
        uint256 before = gasleft();
        address member = faults.prove(1, a, b);
        vm.snapshotValue("LogHeads", "proveHybridCold", before - gasleft());
        assertEq(member, address(0xCA11D1DA7E));
    }

    // ── Helpers ──

    function postV1() internal {
        Signed memory v1 = signed(".v1");
        heads.post(
            uint64(vm.parseJsonUint(vector, ".v1.seq")),
            vm.parseJsonBytes32(vector, ".v1.link"),
            0,
            0,
            v1.signature,
            v1.pqSignature
        );
    }

    function postLatching() internal {
        postV1();
        registry.nameTurn();
        LogHeads.HeadV2 memory head = headV2(".latching");
        vm.warp(head.signedAt / 1000);
        Signed memory latching = signed(".latching");
        heads.postV2(head, latching.signature, latching.pqSignature);
    }

    function signed(string memory entry) internal view returns (Signed memory) {
        return Signed({
            digest: vm.parseJsonBytes32(vector, string.concat(entry, ".digest")),
            signature: vm.parseJsonBytes(vector, string.concat(entry, ".signature")),
            pqSignature: vm.parseJsonBytes(vector, string.concat(entry, ".pqSignature"))
        });
    }

    function headV2(string memory entry) internal view returns (LogHeads.HeadV2 memory head) {
        head.seq = uint64(vm.parseJsonUint(vector, string.concat(entry, ".seq")));
        head.link = vm.parseJsonBytes32(vector, string.concat(entry, ".link"));
        head.parentSeq = uint64(vm.parseJsonUint(vector, string.concat(entry, ".parentSeq")));
        head.parentLink = vm.parseJsonBytes32(vector, string.concat(entry, ".parentLink"));
        head.turn = uint64(vm.parseJsonUint(vector, string.concat(entry, ".turn")));
        head.position = uint16(vm.parseJsonUint(vector, string.concat(entry, ".position")));
        head.release = vm.parseJsonBytes32(vector, string.concat(entry, ".release"));
        head.generation = uint64(vm.parseJsonUint(vector, string.concat(entry, ".generation")));
        head.stamp = uint64(vm.parseJsonUint(vector, string.concat(entry, ".stamp")));
        head.signedAt = uint64(vm.parseJsonUint(vector, string.concat(entry, ".signedAt")));
        head.hold = uint8(vm.parseJsonUint(vector, string.concat(entry, ".hold")));
        head.confirmer = vm.parseJsonAddress(vector, string.concat(entry, ".confirmer"));
        head.blockNumber = uint64(vm.parseJsonUint(vector, string.concat(entry, ".blockNumber")));
        head.blockHash = vm.parseJsonBytes32(vector, string.concat(entry, ".blockHash"));
    }

    /// @notice The vector key's ECDSA half over `digest` bound to `pq`, as a forger of that key alone would sign it.
    function forged(bytes32 digest, bytes memory pq) internal pure returns (bytes memory) {
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(KEY, hybridHeadDigest(digest, keccak256(pq)));
        return abi.encodePacked(r, s, v);
    }

    function flipped(bytes memory signature) internal pure returns (bytes memory altered) {
        altered = bytes.concat(signature);
        altered[1000] ^= 0x01;
    }

    /// @notice Every account a post, a verification or a proof reads, cold, as in a fresh transaction: the log heads,
    ///         the fault proofs, the vault, its registry and schedule, the verifier and the key's blob.
    function coolStack() internal {
        (address half0, address half1) = keyStore.halves(target.checkpointSignerPq());
        vm.cool(address(heads));
        vm.cool(address(faults));
        vm.cool(address(target));
        vm.cool(address(registry));
        vm.cool(address(schedule));
        vm.cool(address(pq));
        vm.cool(address(keyStore));
        vm.cool(address(verifier));
        vm.cool(helper);
        vm.cool(half0);
        vm.cool(half1);
    }
}
