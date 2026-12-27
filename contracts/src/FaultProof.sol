// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";
import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {CheckpointStore} from "./CheckpointStore.sol";
import {LogHeads, hybridHeadDigest} from "./LogHeads.sol";
import {OperatorRegistry} from "./OperatorRegistry.sol";
import {OperatorSchedule} from "./OperatorSchedule.sol";
import {PqCheck} from "./PqVerifier.sol";
import {Staking} from "./Staking.sol";
import {Vault} from "./Vault.sol";

/// @title FaultProof (monkey-trading/engine#597, #1691, #1695)
/// @notice Proves that a signer epoch's key signed two histories, in two ways.
/// @notice `prove` takes two `engine.log-head.v2` heads, both signed by one signer epoch's key pair, that bind the
/// same turn, position and release and name different links at the same seq. Each head carries both halves of the
/// pair's signature: ECDSA under the epoch's signer over the head's digest bound to the ML-DSA half
/// (`hybridHeadDigest`), checked first, and ML-DSA-65 under its PQ key, through the vault's `pqVerifier`. A link
/// is the cumulative digest of every command up to its seq, so two links at one seq are two logs. The schedule's
/// assignment at that turn and position names the member, and the release each head binds, with its generation,
/// must be one the assignment recorded. The assignment must have held office under the epoch: `LogHeads` recorded
/// a head of that epoch binding it while it was the turn's current assignment (`boundUnder`), so the
/// epoch's key was in force while the member held it. `FaultProven` names that member, and the engine
/// cuts its operator share by a haircut that decays back to nothing. Each assignment is proven once, so one
/// rollback's many conflicting seqs restart the haircut once, not once per seq.
/// @notice `strike` takes two artefacts of one signer epoch that cannot both be true and strikes the epoch through the
/// vault's checkpoint store (`CheckpointStore.strike`): the epoch's checkpoints that are not settled, inside their
/// challenge window or held, are refused with every later one, the latest moves back, and when the key is the vault's
/// current signer, or the strike refused any checkpoint, the vault retires its signer, withdrawals and claims pause,
/// and the strike asks the schedule to promote the next member at once, which it can only while a member's standby key
/// is promotable. The artefacts are a signed `engine.checkpoint.v3` checkpoint, posted to the vault or not, an
/// `engine.log-head.v1` or `v2` head, an `engine.command-origin.seal.v2` command seal, or a signed API answer
/// (`engine.response.v2`) or stream frame (`engine.frame.v2`) of the trading server, which names the history it comes
/// from: its signer epoch, turn assignment, and a log head's seq and command prefix. Every field a strike reads is
/// signed. Two of them at one seq conflict when they name a different state root, a different command prefix (a
/// checkpoint's prefix, a head's link, an answer's or frame's prefix) or a different seal link; a seal is never
/// compared with a prefix. Checkpoints, heads and answers carry both halves of the epoch's signature, each checked; a
/// frame carries its ML-DSA-65 half only when a chain point signs it, and a seal carries ECDSA alone.
/// @notice A strike whose artefacts all carry both halves pays, once per epoch. The first such proof of an epoch from a
/// recipient committed to it in an earlier block (`commit`) slashes the whole self-bond of the member the artefacts'
/// turn assignments name into this contract, through `Staking.slashBond`, as the epoch's reward. The reward goes to the
/// recipient of the earliest commitment among the epoch's paying proofs that name that member, submitted until the
/// vault's challenge window has passed since the first, and `settle` pays it from then. An artefact names the member
/// of the assignment at the turn and position it signs, if that assignment held office under the epoch; one that did
/// not names no one. Two assignments naming two members, a member with no self-bond, and a proof that includes a seal
/// or an artefact with no ML-DSA-65 half, as a frame between chain points, pay nothing. A copy of
/// another's proof commits after the proof was shown, so a recipient committed before it takes the reward.
/// @notice Artefacts under different signer epochs prove nothing: a promotion starts a new epoch and discards the
/// outgoing epoch's unposted history by design. Neither do censorship and delay, which leave no two signed
/// histories, nor a false root over the true history, which conflicts with no signature (a replay dispute's), nor an
/// answer whose body is false but which names the true history.
/// A key of an epoch an assignment never held office under names no one. Handovers pass one epoch's key from
/// member to member, so that key can name any member that held office under its epoch.
/// @notice Anyone may submit a proof. There is no admin: the vault reference is immutable, and the schedule and
/// staking contract are those the vault's registry names when the proof is submitted. The vault must name this
/// contract among its dispute contracts for `strike` to strike and slash.
contract FaultProof {
    /// @notice The gas a strike that paused the vault keeps for the promotion it asks for: the schedule's scan of a
    /// turn's positions at the member limit, about 4.4M gas with every member read in full before the one it promotes,
    /// with room to spare, so a caller's gas estimate cannot let the strike land with its promotion starved.
    uint256 public constant PROMOTION_GAS = 6_000_000;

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

    /// @notice The kinds of artefact a strike takes, each with its `fields` as `Artefact` encodes them.
    enum Kind {
        Checkpoint,
        HeadV1,
        HeadV2,
        Seal,
        Answer,
        Frame
    }

    /// @notice One artefact of a strike. `fields` is `abi.encode` of: for `Checkpoint`, a `CheckpointStore.Checkpoint`,
    /// posted to the vault or not; for `HeadV1`, `(uint64 epoch, uint64 seq, bytes32 link, uint64 parentSeq, bytes32
    /// parentLink)`; for `HeadV2`, `(uint64 epoch, LogHeads.HeadV2 head)`; for `Seal`, `(uint64 seq, uint64 epoch,
    /// bytes32 link)`; for `Answer` and `Frame`, `(uint64 epoch, uint64 turn, uint16 position, uint64 seq, bytes32
    /// prefix, bytes32 inner)`, `inner` hashing the rest of the answer or frame (`answerDigest`). `signature` is the
    /// ECDSA half and `pqSignature` the ML-DSA-65 half, as the vault and `LogHeads` take them; a seal has none, and a
    /// frame between chain points none. An answer's or frame's ECDSA half signs its digest itself. Every field a strike
    /// reads is signed.
    struct Artefact {
        Kind kind;
        bytes fields;
        bytes signature;
        bytes pqSignature;
    }

    /// @dev What an artefact says of its signer epoch's history at its seq, and the turn assignment it names, `turn`
    /// zero for none. `hybrid` when it carries both halves; `digest` is what its ML-DSA half signs, zero for none.
    struct Claim {
        uint64 epoch;
        uint64 seq;
        bool hybrid;
        bool hasRoot;
        bool hasPrefix;
        bool hasSealLink;
        bytes32 root;
        bytes32 prefix;
        bytes32 sealLink;
        uint64 turn;
        uint16 position;
        bytes32 digest;
    }

    /// @notice Whether a fault has been proven for turn `turn`'s assignment at `position`.
    mapping(uint64 turn => mapping(uint16 position => bool)) public proven;

    /// @notice The block each commitment was first made in (`commit`), zero for one never made.
    mapping(bytes32 commitment => uint256 blockNumber) public commitments;

    /// @notice Signer epoch `epoch`'s reward: `amount` of `token`, the self-bond the epoch's first paying proof slashed
    /// from `member`, which `settle` pays to `recipient` from `settlesAt`, in seconds. `recipient`'s commitment was
    /// made in block `committedAt`, the earliest among the paying proofs naming `member` submitted so far.
    struct Reward {
        address recipient;
        uint64 committedAt;
        address member;
        uint64 settlesAt;
        IERC20 token;
        uint256 amount;
    }

    /// @notice Each signer epoch's reward, all zero while no proof of the epoch has paid.
    mapping(uint64 epoch => Reward) public rewards;
    /// @notice Whether signer epoch `epoch`'s reward has been paid out (`settle`).
    mapping(uint64 epoch => bool) public paid;
    /// @notice The strikes of signer epoch `epoch` proven so far.
    mapping(uint64 epoch => uint256) public strikes;

    /// @notice The enclave holding `member`'s assignment of `turn` at `position`, which held office under
    /// `signerEpoch`, signed two heads under it naming different links at `seq`.
    event FaultProven(address indexed member, uint64 indexed turn, uint16 position, uint64 signerEpoch, uint64 seq);
    /// @notice `prover` proved that signer epoch `epoch`'s key signed two histories at `seq`, in artefacts of kinds
    /// `kindA` and `kindB`, which struck the epoch. `hybrid` when both carry both halves; `member` is the one member
    /// their assignments name, zero for none; `recipient` is the recipient this proof made the epoch's reward go to,
    /// zero when it did not; `taken` is the MONKEY of `member`'s self-bond this proof slashed into the reward, zero but
    /// for the epoch's first paying proof.
    event EquivocationProven(
        uint64 indexed epoch,
        uint64 seq,
        address indexed prover,
        Kind kindA,
        Kind kindB,
        bool hybrid,
        address member,
        address recipient,
        uint256 taken
    );
    /// @notice `commitment` was first made in block `blockNumber`.
    event ProofCommitted(bytes32 indexed commitment, uint256 blockNumber);
    /// @notice Signer epoch `epoch`'s reward, `amount` MONKEY, was paid to `recipient`.
    event RewardPaid(uint64 indexed epoch, address indexed recipient, uint256 amount);

    error NotConflicting();
    error DifferentAssignment();
    error AlreadyProven(uint64 turn, uint16 position);
    error InvalidSigner();
    error InvalidPqSignature();
    error NoSchedule();
    error NoAssignment(uint64 turn, uint16 position);
    error ReleaseNotAssigned(bytes32 release, uint64 generation);
    error EpochNotBound(uint64 epoch, uint64 turn, uint16 position);
    /// @notice `answerDigest` was asked for a kind that is neither an answer nor a frame.
    error NotAnAnswer(Kind kind);
    /// @notice A strike that paused the vault had less than `PROMOTION_GAS` left for its promotion.
    error PromotionGasShort(uint256 left);
    /// @notice No proof of signer epoch `epoch` has paid.
    error NoReward(uint64 epoch);
    /// @notice Signer epoch `epoch`'s reward has been paid out.
    error AlreadyPaid(uint64 epoch);
    /// @notice Signer epoch `epoch`'s reward pays from `settlesAt`.
    error RewardOpen(uint64 epoch, uint256 settlesAt);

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
        _requirePq(keyId, digestA, a.pqSignature);
        _requirePq(keyId, digestB, b.pqSignature);
        proven[x.turn][x.position] = true;
        emit FaultProven(member, x.turn, x.position, epoch, x.seq);
    }

    /// @notice Commits to a strike's proof and the recipient its payment goes to: `commitment` is
    /// `commitmentOf(a, b, recipient)`, which names neither artefact, so the commit shows nothing a copier could
    /// prove. Only a commitment's first block counts; a strike from a later block may make its recipient the epoch's.
    function commit(bytes32 commitment) external {
        if (commitments[commitment] != 0) return;
        commitments[commitment] = block.number;
        emit ProofCommitted(commitment, block.number);
    }

    /// @notice The commitment to the proof `a` and `b` paying `recipient` (`commit`).
    function commitmentOf(Artefact calldata a, Artefact calldata b, address recipient) public pure returns (bytes32) {
        return keccak256(abi.encode(keccak256(abi.encode(a, b)), recipient));
    }

    /// @notice Strikes the signer epoch whose key signed `a` and `b`, two artefacts at one seq that conflict, as the
    /// contract's notice states. When both carry both halves, they name a member and `commitmentOf(a, b, recipient)`
    /// was committed in an earlier block, the proof claims the epoch's reward for `recipient`: the first such proof
    /// slashes the member's self-bond into it, and a later one naming that member takes it over while its commitment is
    /// earlier and the reward has not reached `settlesAt`. Anyone may call; the reward goes only to a committed
    /// recipient. While the strike paused the vault, it then asks the schedule to promote (`OperatorSchedule.promote`),
    /// which anyone may call again if it cannot yet.
    /// @return epoch The signer epoch struck.
    /// @return member The member the artefacts name, zero for none.
    /// @return taken The MONKEY this proof slashed into the epoch's reward.
    /// @dev Reverts unless each artefact decodes as its kind, each artefact's ECDSA half recovers the vault's signer of
    /// its epoch (`InvalidSigner`), both name one epoch and seq and conflict there (`NotConflicting`), each
    /// checkpoint's and head's ML-DSA-65 half, and each answer's and frame's that has one, verifies under the epoch's
    /// PQ key (`InvalidPqSignature`), and the vault names this contract among its dispute contracts
    /// (`CheckpointStore.NotDisputeContract`). The ECDSA halves and the reads come before the ML-DSA verifications,
    /// about 1.6M gas each. A failed slash or promotion does not revert the strike: a slash that fails,
    /// as once the registry follows another vault, claims nothing and leaves the epoch's reward to a later proof. A
    /// strike that paused the vault reverts `PromotionGasShort` unless `PROMOTION_GAS` is left for its promotion.
    function strike(Artefact calldata a, Artefact calldata b, address recipient)
        external
        returns (uint64 epoch, address member, uint256 taken)
    {
        Claim memory x = _claim(a);
        Claim memory y = _claim(b);
        if (x.epoch != y.epoch || x.seq != y.seq || !_conflicts(x, y)) revert NotConflicting();
        epoch = x.epoch;
        bool hybrid = x.hybrid && y.hybrid;
        if (hybrid) member = _named(epoch, x, y);
        bytes32 keyId = vault.signerPqAtEpoch(epoch);
        if (x.digest != 0) _requirePq(keyId, x.digest, a.pqSignature);
        if (y.digest != 0) _requirePq(keyId, y.digest, b.pqSignature);
        (, bool paused) = vault.checkpointStore().strike(epoch);
        ++strikes[epoch];
        address payee;
        if (member != address(0) && recipient != address(0)) {
            uint256 at = commitments[commitmentOf(a, b, recipient)];
            if (at != 0 && at < block.number) (payee, taken) = _claimReward(epoch, member, recipient, at);
        }
        emit EquivocationProven(epoch, x.seq, msg.sender, a.kind, b.kind, hybrid, member, payee, taken);
        if (paused) {
            if (gasleft() < PROMOTION_GAS) revert PromotionGasShort(gasleft());
            _promote();
        }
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

    /// @notice The digest the trading server signs for an answer (`Kind.Answer`) or a frame (`Kind.Frame`) with
    /// `fields` as `Artefact` encodes them: keccak-256 over its tag, `engine.response.v2` or `engine.frame.v2`, the
    /// chain id, this vault, and the fields in order, `inner` last, each packed at its width.
    /// @dev Reverts `NotAnAnswer` for any other kind.
    function answerDigest(Kind kind, bytes calldata fields) public view returns (bytes32) {
        if (kind != Kind.Answer && kind != Kind.Frame) revert NotAnAnswer(kind);
        (uint64 epoch, uint64 turn, uint16 position, uint64 seq, bytes32 prefix, bytes32 inner) =
            abi.decode(fields, (uint64, uint64, uint16, uint64, bytes32, bytes32));
        return keccak256(
            abi.encodePacked(
                kind == Kind.Answer ? bytes("engine.response.v2") : bytes("engine.frame.v2"),
                uint64(block.chainid),
                address(vault),
                epoch,
                turn,
                position,
                seq,
                prefix,
                inner
            )
        );
    }

    /// @dev What `artefact` says, once its ECDSA half recovers the vault's signer of its epoch.
    function _claim(Artefact calldata artefact) private view returns (Claim memory claim) {
        Kind kind = artefact.kind;
        if (kind == Kind.Checkpoint) {
            CheckpointStore.Checkpoint memory c = abi.decode(artefact.fields, (CheckpointStore.Checkpoint));
            (claim.epoch, claim.seq, claim.hybrid) = (c.epoch, c.seq, true);
            claim.digest = vault.checkpointStore().checkpointDigest(c);
            _requireSigner(c.epoch, claim.digest, artefact.signature);
            (claim.hasRoot, claim.hasPrefix, claim.hasSealLink) = (true, true, true);
            (claim.root, claim.prefix, claim.sealLink, claim.turn, claim.position) =
            (c.root, c.prefix, c.sealLink, c.turn, c.position);
        } else if (kind == Kind.HeadV1) {
            (uint64 epoch, uint64 seq, bytes32 link, uint64 parentSeq, bytes32 parentLink) =
                abi.decode(artefact.fields, (uint64, uint64, bytes32, uint64, bytes32));
            (claim.epoch, claim.seq, claim.hybrid, claim.hasPrefix, claim.prefix) = (epoch, seq, true, true, link);
            claim.digest = keccak256(
                abi.encodePacked(
                    "engine.log-head.v1", uint64(block.chainid), address(vault), epoch, seq, link, parentSeq, parentLink
                )
            );
            _requireSigner(epoch, hybridHeadDigest(claim.digest, keccak256(artefact.pqSignature)), artefact.signature);
        } else if (kind == Kind.HeadV2) {
            (uint64 epoch, LogHeads.HeadV2 memory head) = abi.decode(artefact.fields, (uint64, LogHeads.HeadV2));
            (claim.epoch, claim.seq, claim.hybrid, claim.hasPrefix, claim.prefix) =
            (epoch, head.seq, true, true, head.link);
            claim.digest = _digest(epoch, head);
            _requireSigner(epoch, hybridHeadDigest(claim.digest, keccak256(artefact.pqSignature)), artefact.signature);
            (claim.turn, claim.position) = (head.turn, head.position);
        } else if (kind == Kind.Seal) {
            (uint64 seq, uint64 epoch, bytes32 link) = abi.decode(artefact.fields, (uint64, uint64, bytes32));
            (claim.epoch, claim.seq, claim.hasSealLink, claim.sealLink) = (epoch, seq, true, link);
            _requireSigner(
                epoch,
                keccak256(
                    abi.encodePacked(
                        "engine.command-origin.seal.v2", uint64(block.chainid), address(vault), seq, epoch, link
                    )
                ),
                artefact.signature
            );
        } else {
            (claim.epoch, claim.turn, claim.position, claim.seq, claim.prefix,) =
                abi.decode(artefact.fields, (uint64, uint64, uint16, uint64, bytes32, bytes32));
            bytes32 digest = answerDigest(kind, artefact.fields);
            _requireSigner(claim.epoch, digest, artefact.signature);
            claim.hasPrefix = true;
            // A frame between chain points carries ECDSA alone; with an ML-DSA half, the strike verifies it.
            if (artefact.pqSignature.length != 0) (claim.hybrid, claim.digest) = (true, digest);
        }
    }

    /// @dev Reverts `InvalidSigner` unless `signature` recovers the vault's signer of `epoch` over `digest`; none
    /// recovers for an epoch the vault has not begun, whose signer is zero.
    function _requireSigner(uint64 epoch, bytes32 digest, bytes calldata signature) private view {
        if (ECDSA.recover(digest, signature) != vault.signerAtEpoch(epoch)) revert InvalidSigner();
    }

    /// @dev Whether `x` and `y`, at one epoch and seq, name a different root, prefix or seal link.
    function _conflicts(Claim memory x, Claim memory y) private pure returns (bool) {
        return (x.hasRoot && y.hasRoot && x.root != y.root) || (x.hasPrefix && y.hasPrefix && x.prefix != y.prefix)
            || (x.hasSealLink && y.hasSealLink && x.sealLink != y.sealLink);
    }

    /// @dev The one member the turn assignments `x` and `y` name, each by the turn and position it signs, counting
    /// only an assignment that held office under `epoch`: one that did not names no one, as turn zero does, so whoever
    /// signs a forged artefact cannot void the slash by naming one. Zero when neither names one, when they name two
    /// members, and with no schedule over this vault.
    function _named(uint64 epoch, Claim memory x, Claim memory y) private view returns (address member) {
        if (x.turn == 0 && y.turn == 0) return address(0);
        OperatorRegistry registry = vault.registry();
        if (address(registry) == address(0)) return address(0);
        OperatorSchedule schedule = registry.schedule();
        if (address(schedule) == address(0)) return address(0);
        LogHeads heads = schedule.logHeads();
        if (address(heads.vault()) != address(vault)) return address(0);
        if (x.turn != 0) member = _assignee(schedule, heads, epoch, x);
        address other = y.turn == 0 ? address(0) : _assignee(schedule, heads, epoch, y);
        if (other == address(0)) return member;
        return member == address(0) || member == other ? other : address(0);
    }

    /// @dev The member of the assignment at `claim`'s turn and position, once it held office under `epoch`; zero
    /// otherwise. Its first revision names the member, whatever release later revisions moved it to.
    function _assignee(OperatorSchedule schedule, LogHeads heads, uint64 epoch, Claim memory claim)
        private
        view
        returns (address)
    {
        (address candidate,) = schedule.revisionOf(claim.turn, claim.position, 0);
        if (candidate == address(0) || !heads.boundUnder(claim.turn, claim.position, epoch)) return address(0);
        return candidate;
    }

    /// @notice Pays signer epoch `epoch`'s reward to its recipient, once its `settlesAt` has passed. Anyone may call.
    /// @dev Reverts `NoReward` while no proof of the epoch has paid, `AlreadyPaid` once it has been paid out and
    /// `RewardOpen` before `settlesAt`.
    function settle(uint64 epoch) external returns (address recipient, uint256 amount) {
        Reward memory reward = rewards[epoch];
        if (reward.recipient == address(0)) revert NoReward(epoch);
        if (paid[epoch]) revert AlreadyPaid(epoch);
        if (block.timestamp < reward.settlesAt) revert RewardOpen(epoch, reward.settlesAt);
        paid[epoch] = true;
        (recipient, amount) = (reward.recipient, reward.amount);
        if (amount != 0) SafeERC20.safeTransfer(reward.token, recipient, amount);
        emit RewardPaid(epoch, recipient, amount);
    }

    /// @dev Claims signer epoch `epoch`'s reward for `recipient`, whose commitment to this proof naming `member` was
    /// made in block `at`. The first claim slashes `member`'s whole self-bond into this contract through the staking
    /// contract the vault's registry names, and holds it until the vault's challenge window has passed; a slash that
    /// fails claims nothing. A later claim naming the same member takes the reward over while its commitment is
    /// earlier and that time has not come. Returns the recipient the claim made the reward's, zero for none, and what
    /// it slashed.
    function _claimReward(uint64 epoch, address member, address recipient, uint256 at)
        private
        returns (address, uint256)
    {
        Reward storage reward = rewards[epoch];
        if (reward.recipient == address(0)) {
            Staking staking = vault.registry().staking();
            try staking.slashBond(member, type(uint256).max, address(this)) returns (uint256 amount) {
                uint64 settlesAt = uint64(block.timestamp) + vault.checkpointStore().challengeWindow();
                rewards[epoch] = Reward(recipient, uint64(at), member, settlesAt, staking.monkey(), amount);
                return (recipient, amount);
            } catch {
                return (address(0), 0);
            }
        }
        if (member != reward.member || at >= reward.committedAt || block.timestamp >= reward.settlesAt) {
            return (address(0), 0);
        }
        (reward.recipient, reward.committedAt) = (recipient, uint64(at));
        return (recipient, 0);
    }

    /// @dev Asks the schedule the vault's registry names to promote, as a strike that paused the vault lets it at once;
    /// a refusal leaves it to a later call.
    function _promote() private {
        OperatorRegistry registry = vault.registry();
        if (address(registry) == address(0)) return;
        OperatorSchedule schedule = registry.schedule();
        if (address(schedule) == address(0)) return;
        try schedule.promote() {} catch {}
    }

    /// @dev The `engine.log-head.v2` digest of `head` under `epoch`, as `LogHeads` computes it for the
    /// current epoch: every field packed after the domain, the chain, the vault and the epoch.
    function _digest(uint64 epoch, LogHeads.HeadV2 memory head) private view returns (bytes32) {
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
