// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {CheckpointStore} from "./CheckpointStore.sol";
import {GovernanceRecord} from "./GovernanceRecord.sol";
import {InputRecords} from "./InputRecords.sol";
import {LogHeads} from "./LogHeads.sol";
import {OperatorRegistry} from "./OperatorRegistry.sol";
import {OperatorSchedule} from "./OperatorSchedule.sol";
import {StrikeReward} from "./StrikeReward.sol";
import {Vault} from "./Vault.sol";

/// @title InputProof (monkey-trading/engine#1693)
/// @notice Strikes a checkpoint whose input counters the contracts the engine mirrors contradict. A checkpoint commits,
/// in its `inputs` digest, a count and running hash for each of six sources, in this order: the vault's deposits, its
/// registry's staking contract, the registry, the registry's schedule, and the vote and fault proof contracts the
/// schedule's governance record names. Each count is how many of the source's mirrored events the checkpoint's state
/// consumed, and each hash is the source's `InputRecords` hash after them; a source the engine does not count is count
/// and hash zero. The digest is `keccak256("engine.inputs.v1" ‖ count ‖ hash for each source in order)`, each count 8
/// bytes big-endian (`inputsDigest`). A stored digest of zero commits six zero counters, and only those: the vault this
/// contract serves runs a log that counts from its first checkpoint, its counters set at genesis, so an honest
/// checkpoint never posts zero, and a zero digest is a dishonest one hiding its counters.
/// @notice Every proof names a checkpoint by its seq and signer epoch, one the vault holds
/// (`CheckpointStore.checkpointAt`) or one kept here, whose signer pair the store checked when it took it, and the
/// counters its digest commits, and proves one source wrong:
/// - `proveMismatch`: the checkpoint counts more of the source's events than the source has emitted, or a hash other
///   than the source's own after that many (`InputRecords.inputHashAt`).
/// - `proveBelow`: an earlier checkpoint of the same signer epoch, signed under the same turn and position, counts more
///   of the source's events than this one. An honest engine's counts never fall from one checkpoint to the next, and
///   the member that assignment names signed both, so it signed a false one, whichever of the two it is.
/// - `proveStale`: the source emitted its `index`-th event more than `allowedLag` before the checkpoint's stamp, and
///   the checkpoint counts fewer. An old count with its true hash passes the other two; this bounds how far behind a
///   checkpoint may report.
/// @notice A proof reads a checkpoint the vault holds at its seq under its signer epoch, or else one kept here
/// (`struck`): what a later proof needs of it, its turn, position and stamp, by seq, signer epoch and stored digest, so
/// a checkpoint the next epoch posts at the same seq, even with the same digest, neither hides nor replaces it. Each
/// strike keeps the checkpoints its proof read, and anyone may keep any checkpoint the vault holds (`keep`). A strike
/// refuses every checkpoint of the epoch still inside its challenge window, and the first proof may land with no
/// commitment, as the member itself could send it on seeing one, through checkpoints of its own choosing: a committed
/// proof whose checkpoints were kept before that strike still reads them, and claims the reward until it is due. So a
/// prover keeps, then commits, then proves: it keeps the checkpoints its proof reads before it commits, and best as
/// each is posted, since a keep sent once the fault is visible can itself be preceded by a strike that refuses them.
/// @notice Each strikes the checkpoint's signer epoch through the vault's checkpoint store (`CheckpointStore.strike`)
/// and pays as `StrikeReward` states. The member the checkpoint's turn and position name loses its whole self-bond, if
/// that assignment held office under the epoch. `bondBurnBps` of the bond is held for the member's appeal, and the
/// earliest committed recipient is paid the rest. A strike that paused the vault promotes. A checkpoint with no turn,
/// or whose assignment never held office under its epoch, names no one and pays nothing.
/// @notice A source is the contract the vault resolves its place to when the proof is submitted: the vault's
/// `depositInputs()`, which counts its deposits by id; the registry's `staking()`; the vault's `registry()`; the
/// registry's `schedule()`, while its log heads follow this vault; and that schedule's governance record's `vote()` and
/// `faultProof()`. `proveMismatch` and `proveStale` reach only a source that resolves to a contract answering
/// `inputCount()`; `proveBelow` reads no source. A stale proof reads a source's whole history, so a source must count
/// from before any checkpoint could leave its events out: the vault's deposits count from the vault's deployment; a
/// schedule emits no counted event before the registry first names it; and the governance record takes only a vote and
/// fault proof contract that have counted nothing (`GovernanceRecord.setGovernanceContracts`), so each resolves with
/// no history from before its recording. The registry and its staking contract, which `Vault.setRegistry` names once,
/// may carry history from before (the launch vault's are the alpha's), which the engine counts from its genesis
/// whether or not the vault names them yet.
/// @notice What the proofs do not cover: the order the engine applies events of different sources in, and the storage
/// the node reads rather than events (the registry's `rotationState`, the turn it names), which only a replay dispute
/// settles; anything about the state the engine builds from its inputs; and a source that does not resolve or count, as
/// the vote and fault proof do not before the governance record names them. A source's counters are judged against the
/// contract its place resolves to now: a schedule replaced for the same vault (`setCustody`, once the vault's signer is
/// retired) makes the schedule, vote and fault proof counters of the checkpoints the vault already holds provable
/// against the new contracts, which a false mismatch strike of an old epoch follows, slashing no one, as the member
/// resolves through the new schedule, and pausing only when the same signer address is installed again. So a move to
/// another schedule deploys a new vault.
/// @notice Anyone may submit a proof. There is no admin: the vault reference and `allowedLag` are immutable. The vault
/// must name this contract among its dispute contracts for a proof to strike and slash.
contract InputProof is StrikeReward {
    /// @notice One source's counter as a checkpoint commits it: the count of its mirrored events consumed and the
    /// source's running hash after them.
    struct InputCounter {
        uint64 count;
        bytes32 hash;
    }

    /// @notice What a proof reads of a checkpoint: its signer epoch, the turn and position it was signed under, its
    /// stamp in milliseconds, and its stored `inputs` digest.
    struct Checkpoint {
        uint64 epoch;
        uint64 turn;
        uint16 position;
        uint64 stamp;
        bytes32 inputs;
    }

    /// @notice What was kept of a checkpoint, by its seq, signer epoch and stored digest; a stamp of zero for none.
    struct Kept {
        uint64 turn;
        uint16 position;
        uint64 stamp;
    }

    /// @notice The kinds of proof, as `InputsProven` names them and the commitments bind them.
    enum Kind {
        Mismatch,
        Below,
        Stale
    }

    /// @notice The sources a checkpoint counts, in the digest's order: `VAULT` is the vault's deposits, which its
    /// `DepositInputs` counts.
    uint8 public constant SOURCES = 6;
    uint8 public constant VAULT = 0;
    uint8 public constant STAKING = 1;
    uint8 public constant REGISTRY = 2;
    uint8 public constant SCHEDULE = 3;
    uint8 public constant VOTE = 4;
    uint8 public constant FAULT_PROOF = 5;

    /// @notice The bounds on `allowedLag`, in seconds. Under an hour, an honest checkpoint could trail an event the
    /// engine counts only once final: an Arbitrum block is final once its batch reaches Ethereum and Ethereum
    /// finalises it, about half an hour in ordinary conditions, before the node's scan and the next checkpoint. Over
    /// seven days, a checkpoint could leave out an election or a rotation set past the seven days' notice it takes
    /// effect after.
    uint64 public constant MIN_ALLOWED_LAG = 1 hours;
    uint64 public constant MAX_ALLOWED_LAG = 7 days;

    /// @dev The gas each read of a source may use: an `InputRecords` read takes two storage reads, so a source that
    /// takes more is not one.
    uint256 private constant READ_GAS = 50_000;

    /// @notice What was kept of each checkpoint a strike's proof read or `keep` named, by seq, signer epoch and stored
    /// `inputs` digest, all zero for none. A seq holds at most one checkpoint of an epoch: a strike that refuses any
    /// retires the signer in force, and a retired signer's epoch posts nothing more.
    mapping(uint64 seq => mapping(uint64 epoch => mapping(bytes32 inputs => Kept))) public struck;

    /// @notice Seconds before a checkpoint's stamp by which every event a source emitted must be counted. The node
    /// holds a checkpoint while the carried stakes are mirrored again and while any counted source has an unconsumed
    /// event older than the lag less a margin, so a delayed finality or scan holds checkpoints back rather than letting
    /// them go stale.
    uint64 public immutable allowedLag;

    /// @notice `prover` proved checkpoint `seq` of signer epoch `epoch` wrong about source `source` by a proof of
    /// `kind`, which struck the epoch. `member` is the member that the checkpoint's turn and position identify. It is
    /// the zero address when they identify no member. `recipient` is the recipient that this proof made the epoch's
    /// reward go to. It is the zero address when this proof did not win the reward for its recipient. `taken` is the
    /// MONKEY this proof slashed from `member`'s self-bond. It is zero for every proof except the epoch's first paying
    /// proof. `bondBurnBps` of `taken` is held for the member's appeal, and the rest is the reward.
    event InputsProven(
        uint64 indexed epoch,
        uint64 indexed seq,
        address indexed prover,
        Kind kind,
        uint8 source,
        address member,
        address recipient,
        uint256 taken
    );

    error InvalidAllowedLag(uint64 allowedLag);
    /// @notice The vault holds no checkpoint at `seq` of signer epoch `epoch`, and none was kept there with the
    /// counters given.
    error UnknownCheckpoint(uint64 seq, uint64 epoch);
    /// @notice The counters given for checkpoint `seq` are not what its `inputs` digest commits.
    error CountersMismatch(uint64 seq);
    error InvalidSource(uint8 source);
    /// @notice Source `source` resolves to no contract that answers `inputCount()`.
    error NotProvable(uint8 source);
    /// @notice The checkpoint's count and hash for source `source` agree with the source.
    error NoMismatch(uint8 source);
    /// @notice `earlier` is not before `seq`.
    error NotEarlier(uint64 earlier, uint64 seq);
    /// @notice Checkpoint `earlier` was not signed under the turn and position checkpoint `seq` was.
    error DifferentAssignment(uint64 earlier, uint64 seq);
    /// @notice The checkpoint counts at least as many of source `source`'s events as the earlier one.
    error NotBelow(uint8 source);
    /// @notice The checkpoint counts source `source`'s `index`-th event, the source has not emitted it, or it was
    /// emitted within `allowedLag` of the checkpoint's stamp.
    error NotStale(uint8 source, uint64 index);

    /// @param vault_ The vault whose checkpoints are proven and whose registry the sources resolve through.
    /// @param allowedLag_ From `MIN_ALLOWED_LAG` to `MAX_ALLOWED_LAG`.
    /// @param bondBurnBps_ The share of each slashed self-bond to hold for the member's appeal, in basis points, from
    /// 1 to 9,999.
    constructor(Vault vault_, uint64 allowedLag_, uint16 bondBurnBps_) StrikeReward(vault_, bondBurnBps_) {
        if (allowedLag_ < MIN_ALLOWED_LAG || allowedLag_ > MAX_ALLOWED_LAG) revert InvalidAllowedLag(allowedLag_);
        allowedLag = allowedLag_;
    }

    /// @notice Proves checkpoint `seq` of signer epoch `epoch`, whose `inputs` digest commits `counters`, wrong about
    /// `source`: its count exceeds the source's `inputCount()`, or its hash is not the source's `inputHashAt(count)`.
    /// Strikes and pays as the contract's notice states; `recipient` claims the reward with a commitment to
    /// `mismatchCommitment(seq, epoch, counters, source, recipient)` made in an earlier block.
    /// @return struckEpoch The signer epoch struck, `epoch`.
    /// @return member The member the checkpoint names, zero for none.
    /// @return taken The MONKEY this proof slashed from the member's self-bond. `bondBurnBps` of it is held for the
    /// member's appeal, and the rest is the epoch's reward.
    /// @dev Reverts `InvalidSource` for a source past the last, `UnknownCheckpoint`, `CountersMismatch`, `NotProvable`,
    /// `NoMismatch`, and as the store's `strike` and `StrikeReward` revert.
    function proveMismatch(
        uint64 seq,
        uint64 epoch,
        InputCounter[SOURCES] calldata counters,
        uint8 source,
        address recipient
    ) external returns (uint64 struckEpoch, address member, uint256 taken) {
        bytes32 commitment = mismatchCommitment(seq, epoch, counters, source, recipient);
        return _strike(Kind.Mismatch, seq, _mismatched(seq, epoch, counters, source), source, recipient, commitment);
    }

    /// @notice Proves checkpoint `seq` of signer epoch `epoch` wrong about `source` against checkpoint `earlier` of
    /// the same epoch, before it: both held or kept, each with the counters its `inputs` digest commits, both signed
    /// under one turn and position, and `seq`'s count below `earlier`'s. Strikes the epoch, keeping both checkpoints,
    /// and pays as the contract's notice states; `recipient` claims the reward with a commitment to
    /// `belowCommitment(seq, epoch, counters, earlier, earlierCounters, source, recipient)` made in an earlier block.
    /// @dev Reverts `NotEarlier`, `InvalidSource`, `UnknownCheckpoint` and `CountersMismatch` for either checkpoint,
    /// `DifferentAssignment`, `NotBelow`, and as the store's `strike` and `StrikeReward` revert.
    function proveBelow(
        uint64 seq,
        uint64 epoch,
        InputCounter[SOURCES] calldata counters,
        uint64 earlier,
        InputCounter[SOURCES] calldata earlierCounters,
        uint8 source,
        address recipient
    ) external returns (uint64 struckEpoch, address member, uint256 taken) {
        bytes32 commitment = belowCommitment(seq, epoch, counters, earlier, earlierCounters, source, recipient);
        Checkpoint memory checkpoint = _below(seq, epoch, counters, earlier, earlierCounters, source);
        return _strike(Kind.Below, seq, checkpoint, source, recipient, commitment);
    }

    /// @notice Proves checkpoint `seq` of signer epoch `epoch`, whose `inputs` digest commits `counters`, stale about
    /// `source`: the source emitted its `index`-th event, counted from one, more than `allowedLag` seconds before the
    /// checkpoint's stamp (`inputTimeAt(index) + allowedLag < stamp / 1000`), and the checkpoint counts fewer than
    /// `index`. Strikes and pays as the contract's notice states; `recipient` claims the reward with a commitment to
    /// `staleCommitment(seq, epoch, counters, source, index, recipient)` made in an earlier block.
    /// @dev Reverts `InvalidSource`, `UnknownCheckpoint`, `CountersMismatch`, `NotProvable`, `NotStale`, and as the
    /// store's `strike` and `StrikeReward` revert.
    function proveStale(
        uint64 seq,
        uint64 epoch,
        InputCounter[SOURCES] calldata counters,
        uint8 source,
        uint64 index,
        address recipient
    ) external returns (uint64 struckEpoch, address member, uint256 taken) {
        bytes32 commitment = staleCommitment(seq, epoch, counters, source, index, recipient);
        return _strike(Kind.Stale, seq, _stale(seq, epoch, counters, source, index), source, recipient, commitment);
    }

    /// @notice The commitment to `proveMismatch(seq, epoch, counters, source, recipient)` (`commit`).
    function mismatchCommitment(
        uint64 seq,
        uint64 epoch,
        InputCounter[SOURCES] calldata counters,
        uint8 source,
        address recipient
    ) public pure returns (bytes32) {
        return _commitment(abi.encode(Kind.Mismatch, seq, epoch, counters, source), recipient);
    }

    /// @notice The commitment to `proveBelow(seq, epoch, counters, earlier, earlierCounters, source, recipient)`
    /// (`commit`).
    function belowCommitment(
        uint64 seq,
        uint64 epoch,
        InputCounter[SOURCES] calldata counters,
        uint64 earlier,
        InputCounter[SOURCES] calldata earlierCounters,
        uint8 source,
        address recipient
    ) public pure returns (bytes32) {
        return _commitment(abi.encode(Kind.Below, seq, epoch, counters, earlier, earlierCounters, source), recipient);
    }

    /// @notice The commitment to `proveStale(seq, epoch, counters, source, index, recipient)` (`commit`).
    function staleCommitment(
        uint64 seq,
        uint64 epoch,
        InputCounter[SOURCES] calldata counters,
        uint8 source,
        uint64 index,
        address recipient
    ) public pure returns (bytes32) {
        return _commitment(abi.encode(Kind.Stale, seq, epoch, counters, source, index), recipient);
    }

    /// @notice Keeps each of `seqs` the vault holds, as a strike keeps the checkpoints its proof reads, so a later
    /// proof still reads it once a strike has refused it; a seq the vault does not hold, never posted or struck, is
    /// passed over. Anyone may call, at any time: a prover keeps the checkpoints its proof reads before it commits.
    function keep(uint64[] calldata seqs) external {
        CheckpointStore store = vault.checkpointStore();
        for (uint256 i; i < seqs.length; ++i) {
            CheckpointStore.Stored memory held = store.checkpointAt(seqs[i]);
            if (held.signer == address(0)) continue;
            _keep(seqs[i], Checkpoint(held.epoch, held.turn, held.position, held.stamp, held.inputs));
        }
    }

    /// @notice The `inputs` digest of `counters`: `keccak256` of `engine.inputs.v1`, then each source's count as 8
    /// bytes big-endian and hash, in order, 256 bytes in all.
    function inputsDigest(InputCounter[SOURCES] calldata counters) public pure returns (bytes32) {
        bytes memory packed = "engine.inputs.v1";
        for (uint256 i; i < SOURCES; ++i) {
            packed = abi.encodePacked(packed, counters[i].count, counters[i].hash);
        }
        return keccak256(packed);
    }

    /// @notice The contract source `source` resolves to now, as the contract's notice states; zero for none.
    /// @dev Reverts `InvalidSource` for a source past the last.
    function sourceOf(uint8 source) public view returns (address) {
        _index(source);
        if (source == VAULT) return address(vault.depositInputs());
        OperatorRegistry registry = vault.registry();
        if (address(registry) == address(0)) return address(0);
        if (source == STAKING) return address(registry.staking());
        if (source == REGISTRY) return address(registry);
        (OperatorSchedule schedule,) = _schedule();
        if (address(schedule) == address(0) || source == SCHEDULE) return address(schedule);
        GovernanceRecord record = schedule.governanceRecord();
        return source == VOTE ? address(record.vote()) : address(record.faultProof());
    }

    /// @dev Checkpoint `seq` of signer epoch `epoch`, once its `inputs` digest commits `counters` and its counter for
    /// `source` disagrees with the source, as `proveMismatch` states.
    function _mismatched(uint64 seq, uint64 epoch, InputCounter[SOURCES] calldata counters, uint8 source)
        private
        view
        returns (Checkpoint memory checkpoint)
    {
        checkpoint = _checkpoint(seq, epoch, counters);
        InputCounter calldata claimed = counters[_index(source)];
        address records = _counting(source);
        uint256 count = _read(source, records, abi.encodeCall(InputRecords.inputCount, ()));
        if (claimed.count <= count) {
            bytes32 hash = bytes32(_read(source, records, abi.encodeCall(InputRecords.inputHashAt, (claimed.count))));
            if (hash == claimed.hash) revert NoMismatch(source);
        }
    }

    /// @dev Checkpoint `seq` of signer epoch `epoch`, once it and `earlier`, of the same epoch, commit the counters
    /// given, were signed under one turn and position, and `seq` counts fewer of `source`'s events, as `proveBelow`
    /// states; keeps `earlier`, which the strike that follows may refuse, for a later proof of the pair.
    function _below(
        uint64 seq,
        uint64 epoch,
        InputCounter[SOURCES] calldata counters,
        uint64 earlier,
        InputCounter[SOURCES] calldata earlierCounters,
        uint8 source
    ) private returns (Checkpoint memory checkpoint) {
        if (earlier >= seq) revert NotEarlier(earlier, seq);
        uint256 index = _index(source);
        checkpoint = _checkpoint(seq, epoch, counters);
        Checkpoint memory before = _checkpoint(earlier, epoch, earlierCounters);
        if (before.turn != checkpoint.turn || before.position != checkpoint.position) {
            revert DifferentAssignment(earlier, seq);
        }
        if (counters[index].count >= earlierCounters[index].count) revert NotBelow(source);
        _keep(earlier, before);
    }

    /// @dev Checkpoint `seq` of signer epoch `epoch`, once its `inputs` digest commits `counters` and it leaves out
    /// `source`'s `index`-th event past `allowedLag`, as `proveStale` states.
    function _stale(uint64 seq, uint64 epoch, InputCounter[SOURCES] calldata counters, uint8 source, uint64 index)
        private
        view
        returns (Checkpoint memory checkpoint)
    {
        checkpoint = _checkpoint(seq, epoch, counters);
        if (counters[_index(source)].count >= index) revert NotStale(source, index);
        address records = _counting(source);
        if (_read(source, records, abi.encodeCall(InputRecords.inputCount, ())) < index) {
            revert NotStale(source, index);
        }
        uint256 emittedAt = _read(source, records, abi.encodeCall(InputRecords.inputTimeAt, (index)));
        if (emittedAt + allowedLag >= checkpoint.stamp / 1000) revert NotStale(source, index);
    }

    /// @dev Keeps checkpoint `seq`, then strikes its epoch for a proof of `kind` about `source`, and claims the epoch's
    /// reward for `recipient` when the checkpoint names a member and `commitment` was made in an earlier block.
    function _strike(
        Kind kind,
        uint64 seq,
        Checkpoint memory checkpoint,
        uint8 source,
        address recipient,
        bytes32 commitment
    ) private returns (uint64 epoch, address member, uint256 taken) {
        _keep(seq, checkpoint);
        epoch = checkpoint.epoch;
        member = _named(epoch, checkpoint.turn, checkpoint.position);
        (, bool paused) = vault.checkpointStore().strike(epoch);
        address payee;
        if (member != address(0) && recipient != address(0)) {
            uint256 at = commitments[commitment];
            if (at != 0 && at < block.number) (payee, taken) = _claimReward(epoch, member, recipient, at);
        }
        emit InputsProven(epoch, seq, msg.sender, kind, source, member, payee, taken);
        _promoteIfPaused(paused);
    }

    /// @dev Checkpoint `seq` of signer epoch `epoch` whose `inputs` digest commits `counters`, its digest's preimage
    /// or six zero counters for a digest of zero: the one the vault holds when it is that epoch's, or else one kept
    /// here. Reverts `CountersMismatch` when the vault holds that epoch's at `seq` and it commits other counters, none
    /// kept committing these, and `UnknownCheckpoint` when it holds none.
    function _checkpoint(uint64 seq, uint64 epoch, InputCounter[SOURCES] calldata counters)
        private
        view
        returns (Checkpoint memory checkpoint)
    {
        CheckpointStore.Stored memory held = vault.checkpointStore().checkpointAt(seq);
        bool holds = held.signer != address(0) && held.epoch == epoch;
        bytes32 digest = inputsDigest(counters);
        bool zero = _zero(counters);
        if (holds && (held.inputs == 0 ? zero : held.inputs == digest)) {
            return Checkpoint(epoch, held.turn, held.position, held.stamp, held.inputs);
        }
        Kept memory kept = struck[seq][epoch][digest];
        if (kept.stamp == 0 && zero) (kept, digest) = (struck[seq][epoch][0], 0);
        if (kept.stamp != 0) return Checkpoint(epoch, kept.turn, kept.position, kept.stamp, digest);
        if (!holds) revert UnknownCheckpoint(seq, epoch);
        revert CountersMismatch(seq);
    }

    /// @dev Keeps what a later proof needs of checkpoint `seq`, by its seq, signer epoch and stored digest.
    function _keep(uint64 seq, Checkpoint memory checkpoint) private {
        struck[seq][checkpoint.epoch][checkpoint.inputs] = Kept(checkpoint.turn, checkpoint.position, checkpoint.stamp);
    }

    /// @dev Whether every one of `counters` is count and hash zero.
    function _zero(InputCounter[SOURCES] calldata counters) private pure returns (bool) {
        for (uint256 i; i < SOURCES; ++i) {
            if (counters[i].count != 0 || counters[i].hash != 0) return false;
        }
        return true;
    }

    /// @dev The member of the assignment at `turn` and `position`, once it held office under `epoch`; zero with no
    /// schedule over this vault, and for turn zero, which no schedule assigns.
    function _named(uint64 epoch, uint64 turn, uint16 position) private view returns (address) {
        (OperatorSchedule schedule, LogHeads heads) = _schedule();
        if (address(schedule) == address(0)) return address(0);
        return _assignee(schedule, heads, epoch, turn, position);
    }

    /// @dev `source` as an index into the counters, reverting `InvalidSource` past the last.
    function _index(uint8 source) private pure returns (uint256) {
        if (source >= SOURCES) revert InvalidSource(source);
        return source;
    }

    /// @dev The contract `source` resolves to, reverting `NotProvable` when it resolves to none.
    function _counting(uint8 source) private view returns (address records) {
        records = sourceOf(source);
        if (records == address(0)) revert NotProvable(source);
    }

    /// @dev The word `records` answers `query` with, read with at most `READ_GAS`, reverting `NotProvable` for `source`
    /// unless the call succeeds with exactly one word: a contract that does not count, or has no code, answers none.
    function _read(uint8 source, address records, bytes memory query) private view returns (uint256 word) {
        bool ok;
        assembly ("memory-safe") {
            ok := staticcall(READ_GAS, records, add(query, 32), mload(query), 0, 0)
            ok := and(ok, eq(returndatasize(), 32))
            if ok {
                returndatacopy(0, 0, 32)
                word := mload(0)
            }
        }
        if (!ok) revert NotProvable(source);
    }

    /// @dev The commitment to the proof `abi.encode`d as `proof` paying `recipient`.
    function _commitment(bytes memory proof, address recipient) private pure returns (bytes32) {
        return keccak256(abi.encode(keccak256(proof), recipient));
    }
}
