// SPDX-License-Identifier: Apache-2.0
pragma solidity ^0.8.26;

import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {ARB_SYS} from "./ArbSys.sol";
import {CheckpointStore} from "./CheckpointStore.sol";
import {OperatorRegistry} from "./OperatorRegistry.sol";
import {OperatorSchedule} from "./OperatorSchedule.sol";
import {PqCheck} from "./PqVerifier.sol";
import {Vault} from "./Vault.sol";

/// @notice The digest a log head's ECDSA half signs: the head's digest bound to the keccak-256 of its ML-DSA-65 half,
/// which signs the head's digest alone, so no one without the ECDSA key can pair a head with another ML-DSA half.
function hybridHeadDigest(bytes32 digest, bytes32 pqHash) pure returns (bytes32) {
    return keccak256(abi.encodePacked("engine.log-head.hybrid.v1", digest, pqHash));
}

/// @title The engine's on-chain log heads (monkey-trading/engine#541, #595).
/// @notice The enclave posts its newest released `(seq, link)`, signed off the sequencer. `link` is
/// the cumulative command-prefix digest: a running hash over every command's sealed bytes that
/// checkpoints do not reset, so a posted head commits to the whole history, not just the state since
/// the last checkpoint. Every post names its parent — the previously accepted head of the same signer
/// epoch — and the contract requires the parent to match what it holds, so a longer divergent copy
/// cannot overwrite the anchor without extending it. A signer rotation isolates chains: while an
/// epoch holds no head, its held seq is the sentinel 0 and the contract does not check the parent a post names, and
/// the first post of an epoch names the zero parent by convention. A node restarting from a log the posted head
/// does not hold refuses to start, naming the range.
/// @notice While a turn of the vault's registry's schedule names the operator, heads are
/// `engine.log-head.v2` heartbeats: each binds the turn assignment whose keys the enclave holds and
/// the time it was signed, which must be within the schedule's `headTolerance` of the block's, or,
/// for a head signed through a benchmark-sync hold or a trusted-time halt, a recent Arbitrum block, so
/// a host cannot bank heads and post them late. The schedule counts missed heartbeats from the
/// latest head's `postedAt`. Otherwise heads are hourly `engine.log-head.v1` anchors.
/// @notice The first head binding a turn's current assignment latches it: once, immutably, the
/// block time, signer epoch, member, release and generation. Each signer epoch whose head binds it
/// while it is current records that the assignment held office under that epoch (`boundUnder`), the
/// only epochs `FaultProof` takes a fault of the assignment in. Each epoch's newest verified v2 head's
/// release names the enclave holding the keys, whichever assignment it binds, and `keyHolder` names
/// that enclave's candidate for the schedule's skips and promotions, but for an epoch a strike marked
/// (`CheckpointStore.epochStruck`), whose key signed what the log does not support, so whose heads name no one.
/// @notice Every head carries the enclave's ML-DSA-65 signature over its digest beside the ECDSA one,
/// which signs the digest bound to the ML-DSA half's keccak-256 (`hybridHeadDigest`), so the pair is the
/// signer's as a whole and a relayer cannot swap in another half; the contract stores that hash
/// (`pqCommitments`) and emits it with the half itself, which off-chain checkers read from the log
/// whoever relayed the head and however. The ECDSA half is
/// checked on every head, and is all an ordinary head needs: it moves the heartbeat clock (`postedAt`)
/// and the chain of heads, and nothing else. The ML-DSA half is checked here, through the vault's
/// `pqVerifier` against the epoch's PQ key, only for a head that binds an epoch or latches an
/// assignment, names a release other than the epoch's verified one (`headRelease`), or is signed since
/// the schedule's `registryTurn` began while the verified head was not, as each changes what
/// `keyHolder` reads; such a head reverts unless both halves verify. Any other head becomes the
/// epoch's verified head only once a caller relying on it submits its ML-DSA signature against the
/// stored hash (`verifyHead`), as before a promotion fixes the epoch's head. Release, key holder and
/// promotion read only the verified head (`verifiedHeads`), so a head whose ML-DSA half fails is
/// passed over and the last verified head stands. Off-chain checkers verify every head's ML-DSA half
/// as its `HeadPosted` or `HeadPostedV2` log carries it. Every signer epoch holds a PQ key, a promoted standby key's
/// pair included.
/// Trust: the same single accepted operator dependency as the vault's checkpoints — the attested
/// enclave key the vault names. There is no admin: the vault reference is immutable, and a new
/// vault deployment pairs with a new LogHeads.
contract LogHeads {
    Vault public immutable vault;

    /// @notice An epoch's newest posted head. `signedAt` is a v2 head's signing time in
    /// milliseconds, zero for v1; `boundBlock` is a held head's Arbitrum block, zero otherwise;
    /// `postedAt` is the block time of the post.
    struct Head {
        uint64 seq;
        bytes32 link;
        uint64 signedAt;
        uint64 boundBlock;
        uint64 postedAt;
    }

    /// @notice An `engine.log-head.v2` head. `turn` and `position` name the assignment whose keys the
    /// enclave holds, `release` the enclave's release and `generation` the assignment's; `stamp` is
    /// the sequencer stamp at `seq` and `signedAt` the signing time, both in milliseconds; `hold` is
    /// 0 for a live head, 1 through a benchmark-sync hold and 2 through a trusted-time halt;
    /// `confirmer` is the member whose enclave confirmed holding the log through `seq`, bound but not
    /// checked; `blockNumber` and `blockHash` are a recent Arbitrum block for a held head, zero for a
    /// live one.
    /// @dev Any other `hold` reverts `InvalidHold`.
    struct HeadV2 {
        uint64 seq;
        bytes32 link;
        uint64 parentSeq;
        bytes32 parentLink;
        uint64 turn;
        uint16 position;
        bytes32 release;
        uint64 generation;
        uint64 stamp;
        uint64 signedAt;
        uint8 hold;
        address confirmer;
        uint64 blockNumber;
        bytes32 blockHash;
    }

    /// @notice What `verifyHead` checks an epoch's newest posted head against: its digest, and the
    /// keccak-256 of the ML-DSA-65 signature its post carried.
    struct PqCommitment {
        bytes32 digest;
        bytes32 pqHash;
    }

    /// @notice The first head binding an assignment of a turn, while it was the turn's current one.
    struct Latch {
        uint64 at;
        uint64 signerEpoch;
        address member;
        bytes32 release;
        uint64 generation;
    }

    uint8 private constant LIVE = 0;
    uint8 private constant TIME_HALT = 2;

    /// @dev `OperatorSchedule.Turn.reason` for a promotion, as the schedule numbers it.
    uint8 private constant REASON_PROMOTED = 2;

    /// The newest posted head per signer epoch; empty until the first post of that epoch. Its ECDSA half
    /// alone is checked: it moves the heartbeat clock and the chain of heads, and nothing else.
    mapping(uint64 epoch => Head) public heads;

    /// The newest head per signer epoch whose ML-DSA half verified, when it posted or since (`verifyHead`):
    /// the head `keyHolder` and a promotion read. Empty until the epoch's first.
    mapping(uint64 epoch => Head) public verifiedHeads;

    /// The digest of each epoch's newest posted head and the keccak-256 of the ML-DSA-65 signature it
    /// carried, which `verifyHead` and off-chain checkers hold a submitted or logged half to.
    mapping(uint64 epoch => PqCommitment) public pqCommitments;

    /// The latch of each turn's assignment, by its position; empty until the first head binding it.
    mapping(uint64 turn => mapping(uint16 position => Latch)) public latches;

    /// Whether a head of signer epoch `epoch` bound turn `turn`'s assignment at `position` while it was
    /// the turn in effect's current one, as a latch requires: the epochs the assignment held office under.
    mapping(uint64 turn => mapping(uint16 position => mapping(uint64 epoch => bool))) public boundUnder;

    /// The release of each signer epoch's newest verified v2 head: the enclave that signed it, which holds
    /// the keys whatever assignment it binds, so a member taking a turn asks it first (#596).
    mapping(uint64 epoch => bytes32 release) public headRelease;

    /// @notice A v1 head was recorded as the epoch's newest head; `pqSignature` is the ML-DSA-65 signature its
    /// post carried, and `pqHash` its keccak-256, as `pqCommitments` stores it.
    event HeadPosted(uint64 indexed epoch, uint64 indexed seq, bytes32 link, bytes32 pqHash, bytes pqSignature);
    /// @notice A v2 heartbeat was recorded as the epoch's newest head, `pqHash` and `pqSignature` as
    /// `HeadPosted`'s.
    event HeadPostedV2(
        uint64 indexed epoch,
        uint64 indexed seq,
        bytes32 link,
        uint64 turn,
        uint16 position,
        uint8 hold,
        uint64 signedAt,
        bytes32 pqHash,
        bytes pqSignature
    );
    /// @notice The epoch's newest head became its verified head: both its halves verified.
    event HeadVerified(uint64 indexed epoch, uint64 indexed seq, bytes32 link);
    /// @notice A head latched turn `turn`'s assignment at `position`, as `latches` records it.
    event TurnLatched(
        uint64 indexed turn,
        uint16 indexed position,
        address member,
        uint64 signerEpoch,
        bytes32 release,
        uint64 generation
    );

    error NotNewer(uint64 epoch, uint64 posted, uint64 held);
    error NotParent(uint64 epoch, uint64 parentSeq, bytes32 parentLink, uint64 heldSeq, bytes32 heldLink);
    error InvalidSigner();
    error InvalidPqSignature();
    error PqSignatureNotPosted(uint64 epoch);
    error UseV1();
    error UseV2();
    error InvalidHold(uint8 hold);
    error SigningTimeNotNewer(uint64 signedAt, uint64 held);
    error SigningTimeOutsideTolerance(uint64 signedAt, uint256 blockTimeMs);
    error BlockOutsideWindow(uint64 blockNumber, uint256 current);
    error BlockHashMismatch(uint64 blockNumber);
    error BlockNotNewer(uint64 blockNumber, uint64 bound);
    error BlockBeforeMark(uint64 blockNumber, uint64 marked);

    constructor(Vault vault_) {
        vault = vault_;
    }

    /// @notice Records the engine's newest released head for the current signer epoch, extending
    /// the head the contract already holds, while no turn names the operator (`UseV2` otherwise).
    /// `pqSignature` is the signer's ML-DSA-65 signature over `engine.hybrid.v1 ‖ digest`, and `signature`
    /// its ECDSA signature over `hybridHeadDigest(digest, keccak256(pqSignature))`, the only half checked
    /// here; the contract stores the hash for `verifyHead` and off-chain checkers.
    /// @dev Anyone may relay the call; the signature, not the caller, is the authority. Gas is the
    /// relay incentive: a truncated log is the engine's and its clients' problem, and the post is
    /// what lets a restarted node refuse it. The parent requirement chains posts atomically: the
    /// signer rotation starts a fresh chain, so the parent is not checked while the epoch holds no head, which
    /// the contract reads as a held seq of 0.
    function post(
        uint64 seq,
        bytes32 link,
        uint64 parentSeq,
        bytes32 parentLink,
        bytes calldata signature,
        bytes calldata pqSignature
    ) external {
        (,, uint64 generation) = _rotation();
        if (generation != 0) revert UseV2();
        uint64 epoch = vault.signerEpoch();
        bytes32 digest = keccak256(
            abi.encodePacked(
                "engine.log-head.v1", uint64(block.chainid), address(vault), epoch, seq, link, parentSeq, parentLink
            )
        );
        bytes32 pqHash = _checkSigner(digest, signature, pqSignature);
        _extend(epoch, seq, link, parentSeq, parentLink, false);
        heads[epoch] = Head(seq, link, 0, 0, uint64(block.timestamp));
        emit HeadPosted(epoch, seq, link, _commit(epoch, digest, pqHash), pqSignature);
    }

    /// @notice Records a v2 heartbeat for the current signer epoch while a turn names the operator
    /// (`UseV1` otherwise). It extends the held head as `post` does, except that a held head may
    /// repeat the seq and link it extends. A live head's signing time must be newer than the held
    /// head's and within `headTolerance` of the block's. A held head instead binds an Arbitrum block
    /// among the last `headBlocks`, newer than the one the held head bound and no older than the block
    /// that marked the schedule's latest marked slot, so a cached held head cannot reset a count that
    /// witnesses are advancing. The head counts for the enclave that signed it, whoever relays it.
    /// `signature` and `pqSignature` are as `post` takes them. The ML-DSA half is checked here only for a
    /// head that binds the epoch or latches its assignment, names a release other than `headRelease`, or
    /// is signed since `registryTurn` began while the epoch's verified head was not: such a head reverts
    /// `InvalidPqSignature` unless it verifies, and becomes the epoch's verified head.
    function postV2(HeadV2 calldata head, bytes calldata signature, bytes calldata pqSignature) external {
        (OperatorRegistry registry, bytes32 release, uint64 generation) = _rotation();
        if (generation == 0) revert UseV1();
        uint64 epoch = vault.signerEpoch();
        OperatorSchedule schedule = registry.schedule();
        bytes32 digest = _recordV2(schedule, epoch, head, signature, pqSignature);
        bool binds = _latch(schedule, epoch, release, head);
        _verifyAnchor(schedule, epoch, head, binds, digest, pqSignature);
    }

    /// @dev Records `head` as `epoch`'s newest head, and returns its digest, once `signature` is the signer's
    /// over it bound to `pqSignature`, and it extends the held head and is fresh against `schedule`'s rule.
    function _recordV2(
        OperatorSchedule schedule,
        uint64 epoch,
        HeadV2 calldata head,
        bytes calldata signature,
        bytes calldata pqSignature
    ) private returns (bytes32 digest) {
        digest = _digestV2(epoch, head);
        bytes32 pqHash = _commit(epoch, digest, _checkSigner(digest, signature, pqSignature));
        _extend(epoch, head.seq, head.link, head.parentSeq, head.parentLink, head.hold != LIVE);
        uint64 bound = _checkFresh(schedule, heads[epoch], head);
        heads[epoch] = Head(head.seq, head.link, head.signedAt, bound, uint64(block.timestamp));
        emit HeadPostedV2(
            epoch, head.seq, head.link, head.turn, head.position, head.hold, head.signedAt, pqHash, pqSignature
        );
    }

    /// @dev Makes `head`, `epoch`'s newest head, its verified head once its ML-DSA half verifies over
    /// `digest`, when it `binds` the epoch or latches, or anchors what `keyHolder` reads (`_anchors`);
    /// leaves an ordinary head unverified.
    function _verifyAnchor(
        OperatorSchedule schedule,
        uint64 epoch,
        HeadV2 calldata head,
        bool binds,
        bytes32 digest,
        bytes calldata pqSignature
    ) private {
        if (!binds && !_anchors(schedule, epoch, head)) return;
        _requirePq(vault.signerPqAtEpoch(epoch), digest, pqSignature);
        headRelease[epoch] = head.release;
        _verified(epoch);
    }

    /// @notice Makes signer epoch `epoch`'s newest posted head its verified head once `pqSignature`, the
    /// ML-DSA-65 signature that head's post carried, verifies over its digest against the epoch's PQ key:
    /// what a caller relying on the head submits, as before a promotion fixes the epoch's latest head. A
    /// signature other than the one posted reverts `PqSignatureNotPosted`, and one that does not verify
    /// `InvalidPqSignature`, so a head whose ML-DSA half fails is passed over and the verified head stands.
    /// Anyone may call. The epoch's `headRelease` stays: a v2 head that named another release, or freshened
    /// a stale one, was verified as it posted.
    function verifyHead(uint64 epoch, bytes calldata pqSignature) external {
        PqCommitment storage commitment = pqCommitments[epoch];
        if (keccak256(pqSignature) != commitment.pqHash) revert PqSignatureNotPosted(epoch);
        _requirePq(vault.signerPqAtEpoch(epoch), commitment.digest, pqSignature);
        _verified(epoch);
    }

    /// @dev Stores `epoch`'s newest posted head's `digest` and `pqHash`, the keccak-256 of its ML-DSA
    /// signature, and returns the hash.
    function _commit(uint64 epoch, bytes32 digest, bytes32 pqHash) private returns (bytes32) {
        pqCommitments[epoch] = PqCommitment(digest, pqHash);
        return pqHash;
    }

    /// @dev Makes `epoch`'s newest posted head its verified head.
    function _verified(uint64 epoch) private {
        Head memory head = heads[epoch];
        verifiedHeads[epoch] = head;
        emit HeadVerified(epoch, head.seq, head.link);
    }

    /// @dev Whether `head` changes what `keyHolder` reads of `epoch`'s verified head: it names another
    /// release than `headRelease`, or the verified head was signed before `registryTurn` began and it
    /// was not.
    function _anchors(OperatorSchedule schedule, uint64 epoch, HeadV2 calldata head) private view returns (bool) {
        if (head.release != headRelease[epoch]) return true;
        uint256 since = uint256(schedule.boundary(schedule.registryTurn())) * 1000;
        return verifiedHeads[epoch].signedAt < since && head.signedAt >= since;
    }

    /// @dev Reverts `InvalidPqSignature` unless the vault's `pqVerifier` accepts `pqSignature` as key
    /// `keyId`'s over `digest`.
    function _requirePq(bytes32 keyId, bytes32 digest, bytes calldata pqSignature) private view {
        if (!PqCheck.accepts(vault.pqVerifier(), keyId, digest, pqSignature)) revert InvalidPqSignature();
    }

    /// @dev Reverts unless a live head's signing time, or a held head's block, is fresh against the
    /// epoch's `held` head and the schedule's rule; returns the block a held head binds, zero for a
    /// live one.
    function _checkFresh(OperatorSchedule schedule, Head storage held, HeadV2 calldata head)
        private
        view
        returns (uint64 bound)
    {
        (, uint64 tolerance,, uint16 blocks) = schedule.liveness();
        if (head.hold == LIVE) {
            _checkSigningTime(head.signedAt, held.signedAt, tolerance);
            return 0;
        }
        if (head.hold > TIME_HALT) revert InvalidHold(head.hold);
        (, uint64 marked) = schedule.latestMark();
        _checkBlock(head.blockNumber, head.blockHash, held.boundBlock, marked, blocks);
        return head.blockNumber;
    }

    /// @dev The vault's registry and, while a turn of its schedule names the operator, the member's
    /// release and the turn's generation; zeros without a registry or a turn.
    function _rotation() private view returns (OperatorRegistry registry, bytes32 release, uint64 generation) {
        registry = vault.registry();
        if (address(registry) != address(0)) (, release, generation,) = registry.rotationState();
    }

    /// @dev Reverts `InvalidSigner` unless `signature` is the vault's current signer's over `digest` bound to
    /// `pqSignature`'s keccak-256, which it returns.
    function _checkSigner(bytes32 digest, bytes calldata signature, bytes calldata pqSignature)
        private
        view
        returns (bytes32 pqHash)
    {
        pqHash = keccak256(pqSignature);
        if (ECDSA.recover(hybridHeadDigest(digest, pqHash), signature) != vault.checkpointSigner()) {
            revert InvalidSigner();
        }
    }

    /// @notice The candidate whose enclave holds the vault's signer epoch's keys while a turn of the registry's
    /// schedule names the operator, zero when nothing says. While the epoch's verified head is a v2 head its
    /// enclave signed since the schedule's `registryTurn` began, however late it was relayed, and no strike marked
    /// the epoch, it is the
    /// candidate the registry binds the head's release to for good (`OperatorRegistry.releaseOwner`), so a
    /// release its candidate moved off still names it; zero for a release the registry binds to none, which
    /// leaves the holder unknown. Otherwise no member has taken the keys in the epoch since then, so they are
    /// where it found them: walking back from the turn in effect over turns whose latest assignment no head
    /// latched and no promotion made, a latch by a head of an epoch a strike marked counting as none, the member of
    /// the first turn reached whose latest assignment one did; in
    /// a turn the epoch began in, the member the vault's timelock installed as the operator the registry named,
    /// which a skip that moved the turn on since recorded (`skippedHolder`); else the source of `registryTurn`,
    /// where the walk ends. One step per turn run with no head, each at a cost that does not grow with the
    /// turn's revisions. For an epoch a strike marked, every latch since the epoch began counts as none and no
    /// turn since then holds a promotion, so the walk starts at the turn it would end at, the latest drawn turn whose
    /// boundary is at or before the epoch's start (`_turnSince`), at a cost that does not grow with the turns the
    /// epoch ran unless it began in a turn nobody drew.
    function keyHolder() public view returns (address holder, uint64 epoch) {
        return _keyHolder(false);
    }

    /// @notice Returns the candidate that `keyHolder` would name if a strike marked the vault's signer epoch, and that
    /// epoch. A promotion past such a strike passes over this candidate (`OperatorSchedule.promote`). It also passes
    /// over each member that held an assignment of the turn or the turn's keys.
    function struckHolder() external view returns (address holder, uint64 epoch) {
        return _keyHolder(true);
    }

    /// @dev Returns what `keyHolder` returns. When `assumeStruck` is true, it reads the vault's signer epoch as one
    /// that a strike marked, as `struckHolder` needs.
    function _keyHolder(bool assumeStruck) private view returns (address holder, uint64 epoch) {
        OperatorRegistry registry = vault.registry();
        OperatorSchedule schedule = registry.schedule();
        epoch = vault.signerEpoch();
        uint64 first = schedule.registryTurn();
        if (!assumeStruck) {
            bytes32 release = _freshRelease(epoch, schedule.boundary(first));
            if (release != 0) return (registry.releaseOwner(release), epoch);
        }
        uint64 since = vault.signerSince();
        (uint64 turn, OperatorSchedule.Turn memory named) = schedule.turnAt(uint64(block.timestamp));
        CheckpointStore store = vault.checkpointStore();
        if (assumeStruck || store.epochStruck(epoch)) (turn, named) = _turnSince(schedule, since, turn, first);
        uint64 assumed = assumeStruck ? epoch : 0;
        while (named.reason != REASON_PROMOTED && !_latched(store, turn, named.position, assumed)) {
            if (since >= schedule.boundary(turn)) {
                holder = schedule.skippedHolder(epoch);
                return (holder == address(0) ? named.candidate : holder, epoch);
            }
            holder = named.source;
            if (turn == first) return (holder, epoch);
            turn = named.prior;
            named = schedule.turnOf(turn);
        }
        return (named.candidate, epoch);
    }

    /// @dev The latest drawn turn whose boundary is at or before `since`, or `first` with its own turn when that turn is
    /// later: where `keyHolder`'s walk from `current`, the turn in effect, ends for an epoch that began at `since`. The
    /// turn numbered for `since` is that turn when it was drawn, as it is while every day's turn is, and `first` when it
    /// is earlier; else the schedule walks its drawn turns back to it (`OperatorSchedule.turnAt`), one storage read for
    /// each drawn after `since`.
    function _turnSince(OperatorSchedule schedule, uint64 since, uint64 current, uint64 first)
        private
        view
        returns (uint64 turn, OperatorSchedule.Turn memory named)
    {
        uint64 start = schedule.boundary(0);
        turn = since < start ? 0 : (since - start) / schedule.turnLength();
        if (turn > current) turn = current;
        if (turn >= first) named = schedule.turnOf(turn);
        if (turn >= first && named.candidate == address(0)) (turn, named) = schedule.turnAt(since);
        if (turn < first) (turn, named) = (first, schedule.turnOf(first));
    }

    /// @dev Whether a head latched turn `turn`'s assignment at `position` under an epoch no strike marked: a struck
    /// epoch's heads may be another history's, so they name no key holder. A latch under epoch `assumed` counts as
    /// struck too. `assumed` is zero when no epoch is read as struck. The vault's signer epochs start at 1, so no
    /// latch records epoch zero.
    function _latched(CheckpointStore store, uint64 turn, uint16 position, uint64 assumed) private view returns (bool) {
        Latch storage latch = latches[turn][position];
        return latch.at != 0 && latch.signerEpoch != assumed && !store.epochStruck(latch.signerEpoch);
    }

    /// @notice The release of the vault's signer epoch's verified head while it is a v2 head its enclave signed
    /// since the schedule's `registryTurn` began, however late it was relayed: the release whose enclave
    /// holds the keys, as `keyHolder` reads it. Zero otherwise, as after a verified v1 head, for a head
    /// signed before that turn began, whose enclave an installation since has replaced, or for an epoch a strike
    /// marked.
    function freshRelease() external view returns (bytes32) {
        OperatorSchedule schedule = vault.registry().schedule();
        return _freshRelease(vault.signerEpoch(), schedule.boundary(schedule.registryTurn()));
    }

    /// @notice The key holder and the vault's signer epoch, as `keyHolder` names them, and whether a strike struck the
    /// epoch (`CheckpointStore.epochStruck`), past whose key holder the schedule's promotion runs at once.
    function promotionHolder() external view returns (address holder, uint64 epoch, bool struck) {
        (holder, epoch) = keyHolder();
        struck = vault.checkpointStore().epochStruck(epoch);
    }

    /// @notice What a promotion out of signer epoch `epoch` fixes (`OperatorSchedule.promote`): the epoch's newest
    /// verified head, none for an epoch a strike marked, whose heads may be another history's, and the vault's latest
    /// checkpoint, zeros while it holds none.
    function promotionAnchors(uint64 epoch)
        external
        view
        returns (uint64 headSeq, bytes32 headLink, uint64 checkpointSeq, bytes32 checkpointRoot)
    {
        CheckpointStore store = vault.checkpointStore();
        if (!store.epochStruck(epoch)) (headSeq, headLink) = (verifiedHeads[epoch].seq, verifiedHeads[epoch].link);
        if (store.hasCheckpoint()) (checkpointSeq, checkpointRoot) = (store.latestSeq(), store.latestRoot());
    }

    /// @dev `epoch`'s `headRelease` while its verified head is a v2 head signed at or after `since`, in
    /// seconds, and no strike marked the epoch; zero otherwise.
    function _freshRelease(uint64 epoch, uint64 since) private view returns (bytes32) {
        if (verifiedHeads[epoch].signedAt < uint256(since) * 1000) return bytes32(0);
        return vault.checkpointStore().epochStruck(epoch) ? bytes32(0) : headRelease[epoch];
    }

    /// @dev Reverts unless the head extends the epoch's held head: its parent is the held head, and
    /// its seq is newer, or, with `mayRepeat`, the held head itself.
    function _extend(uint64 epoch, uint64 seq, bytes32 link, uint64 parentSeq, bytes32 parentLink, bool mayRepeat)
        private
        view
    {
        Head storage held = heads[epoch];
        uint64 heldSeq = held.seq;
        if (heldSeq == 0) return;
        bytes32 heldLink = held.link;
        if (parentSeq != heldSeq || parentLink != heldLink) {
            revert NotParent(epoch, parentSeq, parentLink, heldSeq, heldLink);
        }
        if (seq <= heldSeq && !(mayRepeat && seq == heldSeq && link == heldLink)) revert NotNewer(epoch, seq, heldSeq);
    }

    /// @dev Reverts unless a live head's signing time is newer than the held head's and within
    /// `tolerance` seconds of the block time either way.
    function _checkSigningTime(uint64 signedAt, uint64 heldSignedAt, uint64 tolerance) private view {
        if (signedAt <= heldSignedAt) revert SigningTimeNotNewer(signedAt, heldSignedAt);
        uint256 nowMs = block.timestamp * 1000;
        uint256 window = uint256(tolerance) * 1000;
        if (signedAt + window < nowMs || signedAt > nowMs + window) {
            revert SigningTimeOutsideTolerance(signedAt, nowMs);
        }
    }

    /// @dev Reverts unless a held head's block is one of the last `blocks` Arbitrum blocks, with its
    /// hash, newer than `bound` and no older than `marked`.
    function _checkBlock(uint64 blockNumber, bytes32 blockHash, uint64 bound, uint64 marked, uint16 blocks)
        private
        view
    {
        uint256 current = ARB_SYS.arbBlockNumber();
        if (current <= blockNumber || current - blockNumber > blocks) revert BlockOutsideWindow(blockNumber, current);
        if (ARB_SYS.arbBlockHash(blockNumber) != blockHash) revert BlockHashMismatch(blockNumber);
        if (blockNumber <= bound) revert BlockNotNewer(blockNumber, bound);
        if (blockNumber < marked) revert BlockBeforeMark(blockNumber, marked);
    }

    /// @dev When the head's assignment is the turn in effect's current one, on the release the registry
    /// names for its member, records that it held office under `epoch` and latches it if nothing has, and
    /// returns whether it recorded either. A head live or held may; one binding a superseded assignment
    /// still counts as a heartbeat but records nothing.
    function _latch(OperatorSchedule schedule, uint64 epoch, bytes32 release, HeadV2 calldata head)
        private
        returns (bool binds)
    {
        mapping(uint64 => bool) storage bound = boundUnder[head.turn][head.position];
        bool latched = latches[head.turn][head.position].at != 0;
        if (latched && bound[epoch]) return false;
        (uint64 turn, OperatorSchedule.Turn memory current) = schedule.turnAt(uint64(block.timestamp));
        if (
            head.turn != turn || head.position != current.position || head.generation != current.generation
                || head.release != release
        ) return false;
        bound[epoch] = true;
        if (latched) return true;
        latches[turn][head.position] =
            Latch(uint64(block.timestamp), epoch, current.candidate, release, current.generation);
        emit TurnLatched(turn, head.position, current.candidate, epoch, release, current.generation);
        return true;
    }

    /// @dev The `engine.log-head.v2` digest: every field packed after the domain, the chain, the vault
    /// and the epoch, in two parts that concatenate to one packed encoding of 261 bytes.
    function _digestV2(uint64 epoch, HeadV2 calldata head) private view returns (bytes32) {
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
