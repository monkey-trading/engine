// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {LogHeads, hybridHeadDigest} from "./LogHeads.sol";
import {OperatorRegistry} from "./OperatorRegistry.sol";
import {OperatorSchedule} from "./OperatorSchedule.sol";
import {PqCheck} from "./PqVerifier.sol";
import {Vault} from "./Vault.sol";

/// @title FaultProof (monkey-trading/engine#597)
/// @notice Proves that the enclave holding a daily turn's keys signed two histories: two
/// `engine.log-head.v2` heads, both signed by one signer epoch's key pair, that bind the same turn,
/// position and release and name different links at the same seq. Each head carries both halves of the
/// pair's signature: ECDSA under the epoch's signer over the head's digest bound to the ML-DSA half
/// (`hybridHeadDigest`), checked first, and ML-DSA-65 under its PQ key, through the vault's `pqVerifier`.
/// An epoch a promotion began holds no PQ key and checks ECDSA alone (#1602). A link is the cumulative digest of every
/// command up to its seq, so two links at one seq are two logs. The schedule's assignment at that turn
/// and position names the member, and the release each head binds, with its generation, must be one
/// the assignment recorded. The assignment must have held office under the epoch: `LogHeads` recorded
/// a head of that epoch binding it while it was the turn's current assignment (`boundUnder`), so the
/// epoch's key was in force while the member held it. `FaultProven` names that member, and the engine
/// cuts its operator share by a haircut that decays back to nothing.
/// @notice Heads under different signer epochs prove nothing: a promotion starts a new epoch and
/// discards the outgoing epoch's unposted history by design. Neither do heads naming different
/// assignments, or censorship and delay, which leave no two signed histories. A key of an epoch the
/// assignment never held office under, before it took office or after it left, names no one. Handovers
/// pass one epoch's key from member to member, so that key can name any member that held office under
/// its epoch.
/// @notice Each assignment is proven once, so one rollback's many conflicting seqs restart the haircut
/// once, not once per seq. Anyone may submit a proof; stakers, who receive the withheld share, have
/// the reason to pay its gas. There is no admin: the vault reference is immutable, and the schedule is
/// the one the vault's registry names when the proof is submitted.
contract FaultProof {
    /// @notice The vault whose signer history and registry the proofs are checked against.
    Vault public immutable vault;

    /// @notice One head of a proof: the head, its ECDSA and ML-DSA-65 signatures, and the index of the
    /// assignment's revision whose release and generation it binds.
    struct Evidence {
        LogHeads.HeadV2 head;
        bytes signature;
        bytes pqSignature;
        uint256 revision;
    }

    /// @notice Whether a fault has been proven for turn `turn`'s assignment at `position`.
    mapping(uint64 turn => mapping(uint16 position => bool)) public proven;

    /// @notice The enclave holding `member`'s assignment of `turn` at `position`, which held office under
    /// `signerEpoch`, signed two heads under it naming different links at `seq`.
    event FaultProven(address indexed member, uint64 indexed turn, uint16 position, uint64 signerEpoch, uint64 seq);

    error NotConflicting();
    error DifferentAssignment();
    error AlreadyProven(uint64 turn, uint16 position);
    error InvalidSigner();
    error InvalidPqSignature();
    error NoSchedule();
    error NoAssignment(uint64 turn, uint16 position);
    error ReleaseNotAssigned(bytes32 release, uint64 generation);
    error EpochNotBound(uint64 epoch, uint64 turn, uint16 position);

    constructor(Vault vault_) {
        vault = vault_;
    }

    /// @notice Proves the fault `a` and `b` show under `epoch`, and returns the member it names.
    /// @dev Reverts unless the heads name one seq with different links (`NotConflicting`) and one turn,
    /// position and release (`DifferentAssignment`), the assignment is not yet proven (`AlreadyProven`),
    /// both ECDSA signatures, each over its head's digest bound to its ML-DSA half, recover the vault's signer
    /// of `epoch` (`InvalidSigner`), the vault's registry names a schedule over this vault (`NoSchedule`)
    /// that assigned the position (`NoAssignment`), each head's release and generation are the assignment's
    /// revision its evidence names (`ReleaseNotAssigned`), the assignment held office under `epoch`
    /// (`EpochNotBound`), and both ML-DSA-65 signatures verify under the epoch's PQ key (`InvalidPqSignature`).
    function prove(uint64 epoch, Evidence calldata a, Evidence calldata b) external returns (address member) {
        LogHeads.HeadV2 calldata x = a.head;
        LogHeads.HeadV2 calldata y = b.head;
        if (x.seq != y.seq || x.link == y.link) revert NotConflicting();
        if (x.turn != y.turn || x.position != y.position || x.release != y.release) revert DifferentAssignment();
        if (proven[x.turn][x.position]) revert AlreadyProven(x.turn, x.position);
        address signer = vault.signerAtEpoch(epoch);
        bytes32 digestA = _digest(epoch, x);
        bytes32 digestB = _digest(epoch, y);
        if (ECDSA.recover(hybridHeadDigest(digestA, keccak256(a.pqSignature)), a.signature) != signer) {
            revert InvalidSigner();
        }
        if (ECDSA.recover(hybridHeadDigest(digestB, keccak256(b.pqSignature)), b.signature) != signer) {
            revert InvalidSigner();
        }
        // The assignment's checks are reads; the ML-DSA verifications, about 1.6M gas each, come last.
        member = _member(epoch, a, b);
        bytes32 keyId = vault.signerPqAtEpoch(epoch);
        // An epoch a promotion began holds no PQ key and checks ECDSA alone (#1602).
        if (keyId != 0) {
            _requirePq(keyId, digestA, a.pqSignature);
            _requirePq(keyId, digestB, b.pqSignature);
        }
        proven[x.turn][x.position] = true;
        emit FaultProven(member, x.turn, x.position, epoch, x.seq);
    }

    /// @dev Reverts `InvalidPqSignature` unless the vault's `pqVerifier` accepts `pqSignature` as key
    /// `keyId`'s over `digest`.
    function _requirePq(bytes32 keyId, bytes32 digest, bytes calldata pqSignature) private view {
        if (!PqCheck.accepts(vault.pqVerifier(), keyId, digest, pqSignature)) revert InvalidPqSignature();
    }

    /// @dev The member of the heads' assignment, once each head's release and generation are the
    /// revision its evidence names and the assignment held office under `epoch`. The schedule's log heads
    /// must follow this vault, whose epochs `epoch` numbers.
    function _member(uint64 epoch, Evidence calldata a, Evidence calldata b) private view returns (address member) {
        OperatorRegistry registry = vault.registry();
        if (address(registry) == address(0)) revert NoSchedule();
        OperatorSchedule schedule = registry.schedule();
        if (address(schedule) == address(0)) revert NoSchedule();
        LogHeads heads = schedule.logHeads();
        if (address(heads.vault()) != address(vault)) revert NoSchedule();
        member = _checkRevision(schedule, a);
        _checkRevision(schedule, b);
        LogHeads.HeadV2 calldata head = a.head;
        if (!heads.boundUnder(head.turn, head.position, epoch)) revert EpochNotBound(epoch, head.turn, head.position);
    }

    /// @dev The assignment's member, once `evidence`'s head binds the release and generation of the
    /// revision it names; generations count from one, so a revision past the last never matches. One
    /// indexed read per head, so a proof costs the same however many revisions the member adds by moving
    /// its release.
    function _checkRevision(OperatorSchedule schedule, Evidence calldata evidence) private view returns (address) {
        LogHeads.HeadV2 calldata head = evidence.head;
        (address candidate, OperatorSchedule.Revision memory revision) =
            schedule.revisionOf(head.turn, head.position, evidence.revision);
        if (candidate == address(0)) revert NoAssignment(head.turn, head.position);
        if (revision.generation == 0 || revision.release != head.release || revision.generation != head.generation) {
            revert ReleaseNotAssigned(head.release, head.generation);
        }
        return candidate;
    }

    /// @dev The `engine.log-head.v2` digest of `head` under `epoch`, as `LogHeads` computes it for the
    /// current epoch: every field packed after the domain, the chain, the vault and the epoch.
    function _digest(uint64 epoch, LogHeads.HeadV2 calldata head) private view returns (bytes32) {
        return keccak256(
            bytes.concat(
                abi.encodePacked(
                    "engine.log-head.v2",
                    uint64(block.chainid),
                    address(vault),
                    epoch,
                    head.seq,
                    head.link,
                    head.parentSeq,
                    head.parentLink,
                    head.turn
                ),
                abi.encodePacked(
                    head.position,
                    head.release,
                    head.generation,
                    head.stamp,
                    head.signedAt,
                    head.hold,
                    head.confirmer,
                    head.blockNumber,
                    head.blockHash
                )
            )
        );
    }
}
