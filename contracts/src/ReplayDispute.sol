// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";
import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {Availability} from "./Availability.sol";
import {BondEscrow} from "./BondEscrow.sol";
import {CheckpointStore} from "./CheckpointStore.sol";
import {StepStatement} from "./IStepVerifier.sol";
import {PqCheck} from "./PqVerifier.sol";
import {ReplayDisputeExtension} from "./ReplayDisputeExtension.sol";
import {ReplayDisputeState} from "./ReplayDisputeState.sol";
import {ReplayInit} from "./ReplayInit.sol";
import {ReplayProofs} from "./ReplayProofs.sol";
import {Vault} from "./Vault.sol";

/// @title ReplayDispute
/// @notice Settles a challenge of a checkpoint whose state root the published commands do not produce. Anyone bonds a
/// challenge of a checkpoint the vault holds inside its window, naming the state root and command prefix it says the
/// commands reach, and holds the checkpoint and every later one until the challenge resolves. The bond is the replay
/// bond in force, read from the bond escrow.
/// @notice Each call that takes a bond names the posting its caller judged, the checkpoint's seq, signer epoch and
/// posting time, and is refused once that posting is not the one it would bond against: a reorganisation that
/// replaces a posting or a challenge before the call lands takes no bond for what the caller never saw.
/// @notice Each call that takes a bond or a deposit also specifies the most that its caller pays: `maxBond` for
/// `challenge` and `defend`, and `maxDeposit` for `request`. The call reverts when the bond or deposit is above that
/// maximum at the time the call lands. A caller therefore never pays more than it agreed to, whatever the bond escrow's
/// multiplier does in the meantime.
/// @notice A challenge takes up to four defences, each its own game between the challenger and that defender: one
/// reserved for whoever the checkpoint's signer authorizes, the member the checkpoint names or the operator its signer
/// serves (`defendReserved`), and three for anyone (`defend`), each opened within the first move's time. Each open
/// defence posts the replay bond in force, which the game holds itself, outside the escrow and its multiplier; the
/// reserved one posts none, the named member's self-bond standing behind it, so any number of concurrent challenges of
/// a checkpoint cost its signer gas alone. The challenger must win every game; the first defence to win ends the
/// challenge as lost. The cap bounds the proofs an honest challenger of a false root must make; the reserved defence
/// keeps a sham defence that loses on purpose from striking an honest root.
/// @notice A game dissects 16 ways. First the commands between the checkpoint's parent, whose root and prefix both sides
/// take as agreed, and the checkpoint: each round the defender posts 15 claims, a state root and a command prefix each,
/// at points evenly spaced between the agreed point and the disputed one, committed by their hash; the challenger gives
/// them again with its own 15 and the game keeps the first sub-interval where they part. The store's interval cap keeps
/// this to five rounds. With one command left, the defender posts its input commitment I, its seal, its stamp and HALT's
/// digest d, which must extend the agreed prefix to its claimed one, and the dissection goes on over that command's
/// micro-steps: step 0 is INIT(seq, stamp, I), whose continuation hash the game computes (`ReplayInit`), and step
/// `16^horizonLevels` is each side's HALT(d), its claim the state root and d. A claim inside the command is a state root
/// and a continuation hash. Each move has `moveTime` from the move before it, and a side that misses its move loses.
/// @notice With one micro-step left, both sides post the addresses and keys the step reads within one move's time,
/// each list's hash kept, a side posting none listing nothing; a list of more than `maxListWeight` entries is refused.
/// Proving then opens: within `proofWindow` anyone opens a verification session with the verifier, binding the
/// statement and the guest program of the release that was the vault's current one when the checkpoint was posted
/// (`CheckpointStore.postedRelease`), whatever release the checkpoint's assignment names, and a session that verifies
/// within `sessionTime` of its opening decides, the first one first. A malformed command, a list weighing
/// more than `maxListWeight`, or a claim after the step other than the proof's loses; a step whose proof matches
/// neither side's claim loses for both. With no decision by the deadlines the game is inconclusive.
/// @notice From the command dissection's end until proving opens, either side may ask once for the disputed command to
/// be published, posting the availability bond in force as a deposit: Availability publishes it as it does a range and
/// compares it with I. Every clock of the game waits meanwhile and resumes with the time it had left. A publication that
/// matches I pays its publisher's gas from the deposit at Availability's rate and returns the rest. One that contradicts
/// I, or none by the deadline, loses that game for the defender, who posted the I, and returns the deposit. A request
/// strikes nothing by itself: the prefixes it names are the ones this defence posted, so the challenger must still win
/// every other game.
/// @notice Payouts. A lost defence's bond goes to the challenger. A defence that wins gets its own bond back and is
/// paid the challenger's forfeited bond less the escrow's inconclusive share, which is house capital: the rest meets
/// its cost, as no measure of proving cost exists on chain, and a challenger that defends its own challenge and wins it
/// pays at least that share, which doubles with the replay bond's multiplier. When the challenger wins every game, the
/// checkpoint's signer epoch is struck and the challenger's bond returns. The member that the checkpoint identifies
/// loses its whole self-bond. `bondBurnBps` of the self-bond is held for the member's appeal (`BondHolds`), and the
/// challenger is paid the rest. Suppose that no defence won. The challenge is then inconclusive if any of its games
/// ended with no verified proof. It is also inconclusive if any of its games ended with both claims false. The hold
/// then ends, and the checkpoint stands. Every inconclusive forfeit is house capital. The forfeits are the escrow's
/// inconclusive share of the challenger's bond and the same share of the bond of each defence that reached the proof
/// with no verified proof.
/// They also include the whole bond of a defence whose claim and the challenger's were both false. So a member that
/// challenges its own checkpoint and lets it go inconclusive pays those shares, whichever side it takes. House capital
/// is paid to the vault and booked there (`Vault.bookSurplus`). Once the vault's exit has started, the vault books
/// nothing more. House capital then goes to the vault's governance. The governance also chooses where the exit's house
/// remainder goes, through `Vault.releaseHouseRemainder`. The guardian's pause and its retirement of the signer stay
/// the backstop where a proof cannot decide.
/// @notice A game that ends, or a publication that resumes one, once the vault no longer holds the checkpoint as
/// challenged, another dispute having struck it, pays none of this: the challenge closes with every bond and deposit
/// returned.
/// @notice Each challenge is independent: several may hold one checkpoint, and each resolves on its own.
/// @dev Its rarer calls, the publication's, the timeouts, the endings and the reads, run in `ReplayDisputeExtension`,
/// which it delegates every call it does not know to, over the one storage layout `ReplayDisputeState` gives both; the
/// proofs run in `ReplayProofs`. No admin but the vault's timelock, which names the verifier, kept by each session it
/// opens, and raises the horizon. The vault must name this contract among its dispute contracts before it can bond,
/// hold or strike: deployed unnamed, it is disabled until the timelock names it. Payments the game holds are credited
/// and paid out on `claim`.
contract ReplayDispute is ReplayDisputeState {
    using SafeERC20 for IERC20;

    /// @notice The contract that hashes INIT's continuation, deployed with the game.
    ReplayInit public immutable init;
    /// @notice The contract that opens verification sessions and concludes games by their proofs, deployed with the
    /// game.
    ReplayProofs public immutable proofs;
    /// @notice The contract this one delegates the calls it does not know to, deployed before it with the same terms.
    ReplayDisputeExtension public immutable extension;

    /// @param vault_ The vault, already deployed, whose store names its holds.
    /// @param escrow_ The bond escrow over that vault.
    /// @param availability_ The vault's availability challenges, which publish a requested command.
    /// @param extension_ The extension, deployed with the same vault, escrow, Availability, genesis root, times and list
    /// weight.
    /// @param genesisRoot_ The state root of an empty engine, before a log's first command.
    /// @param times The move time, the proof window and the session time, in seconds: each from a minute to a day,
    /// the proof window to 7 days.
    /// @param maxListWeight_ The most a side's list may weigh, at least one.
    /// @param horizonLevels_ The rounds of 16 a command's micro-steps take, from 1 to `MAX_HORIZON_LEVELS`.
    constructor(
        Vault vault_,
        BondEscrow escrow_,
        Availability availability_,
        ReplayDisputeExtension extension_,
        bytes32 genesisRoot_,
        uint64[3] memory times,
        uint64 maxListWeight_,
        uint8 horizonLevels_
    ) ReplayDisputeState(vault_, escrow_, availability_, genesisRoot_, times, maxListWeight_) {
        if (horizonLevels_ == 0 || horizonLevels_ > MAX_HORIZON_LEVELS) {
            revert InvalidHorizon(horizonLevels_);
        }
        if (
            extension_.vault() != vault_ || extension_.escrow() != escrow_ || extension_.availability() != availability_
                || extension_.genesisRoot() != genesisRoot_ || extension_.moveTime() != times[0]
                || extension_.proofWindow() != times[1] || extension_.sessionTime() != times[2]
                || extension_.maxListWeight() != maxListWeight_
        ) revert WrongExtension();
        horizonLevels = horizonLevels_;
        extension = extension_;
        init = new ReplayInit();
        proofs = new ReplayProofs(vault_);
    }

    /// @notice Runs every call this contract does not know in `extension`, over this contract's storage.
    fallback() external {
        address target = address(extension);
        assembly ("memory-safe") {
            calldatacopy(0, 0, calldatasize())
            let ok := delegatecall(gas(), target, 0, calldatasize(), 0, 0)
            returndatacopy(0, 0, returndatasize())
            if iszero(ok) { revert(0, returndatasize()) }
            return(0, returndatasize())
        }
    }

    /// @notice Bonds a challenge of checkpoint `seq`, saying the commands it covers reach `claim`, a state root and a
    /// command prefix, and holds it and every later checkpoint until the challenge resolves. The caller pays the replay
    /// bond in force, approving this contract for it first.
    /// @param epoch The signer epoch the challenged posting was signed under, as the caller read it.
    /// @param postedAt When the challenged posting was posted, as the caller read it.
    /// @param maxBond The most that the caller pays as the bond, in USDC base units.
    /// @return id The challenge's id.
    /// @dev Reverts with:
    /// - `BondAboveMax` when the replay bond is above `maxBond`;
    /// - `NotChallengeable` unless the vault holds the checkpoint inside its window;
    /// - `PostingChanged` unless the posting it holds at `seq` has `epoch` and `postedAt`;
    /// - `SameClaim` for the checkpoint's own root and prefix.
    function challenge(uint64 seq, uint64 epoch, uint64 postedAt, Claim calldata claim, uint256 maxBond)
        external
        returns (uint256 id)
    {
        uint256 amount = escrow.bondOf(BondEscrow.Kind.Replay);
        if (amount > maxBond) revert BondAboveMax(amount, maxBond);
        CheckpointStore.Stored memory record = store.checkpointAt(seq);
        if (record.signer == address(0) || store.payableFrom(seq) <= block.timestamp) revert NotChallengeable(seq);
        if (record.epoch != epoch || record.postedAt != postedAt) revert PostingChanged(seq);
        if (claim.root == record.root && claim.second == record.prefix) revert SameClaim();
        id = ++challengeCount;
        Challenge storage c = challenges[id];
        (c.challenger, c.seq, c.status, c.postedAt, c.openedAt) =
        (msg.sender, seq, Status.Open, record.postedAt, uint64(block.timestamp));
        (c.epoch, c.turn, c.position, c.root, c.prefix) =
        (record.epoch, record.turn, record.position, record.root, record.prefix);
        c.release = store.postedRelease(seq);
        c.claim = claim;
        (bool hasParent, uint64 parentSeq, bytes32 parentPrefix) = store.parentOf(seq);
        if (hasParent) (c.start, c.origin) = (parentSeq + 1, Claim(store.checkpointRoots(parentSeq), parentPrefix));
        else c.origin = Claim(genesisRoot, 0);
        usdc.safeTransferFrom(msg.sender, address(this), amount);
        usdc.forceApprove(address(escrow), amount);
        (c.bond,) = escrow.post(BondEscrow.Kind.Replay, msg.sender);
        holds.hold(seq);
        emit Challenged(id, seq, msg.sender, claim, amount);
    }

    /// @notice Opens a defence of challenge `id` in one of its open slots, the caller its defender, within the first
    /// move's time. The caller names the posting the challenge holds, the checkpoint's `seq`, signer `epoch` and
    /// `postedAt`, as it judged them, and pays the replay bond in force, approving this contract for it first.
    /// @param maxBond The most that the caller pays as the bond, in USDC base units.
    /// @return game The defence's game.
    /// @dev Reverts with:
    /// - `NotOpen` unless the challenge is open;
    /// - `DefencesClosed` past the first move's time;
    /// - `NotTheChallenge` unless challenge `id` holds that posting;
    /// - `SlotTaken` with every open slot taken;
    /// - `BondAboveMax` when the replay bond is above `maxBond`.
    function defend(uint256 id, uint64 seq, uint64 epoch, uint64 postedAt, uint256 maxBond)
        external
        returns (uint256 game)
    {
        Challenge storage c = _openChallenge(id);
        if (c.seq != seq || c.epoch != epoch || c.postedAt != postedAt) revert NotTheChallenge(id);
        uint256 slot = RESERVED + 1;
        while (slot < SLOTS && c.defences & (1 << slot) != 0) ++slot;
        if (slot == SLOTS) revert SlotTaken(id, slot);
        return _defend(id, c, slot, maxBond);
    }

    /// @notice Opens challenge `id`'s reserved defence, the caller its defender, within the first move's time: the
    /// checkpoint's signer authorizes the caller with both halves of its pair over `reservedDigest(id, caller)`, so the
    /// member the checkpoint names, or the operator its signer serves, always has a defence. For a checkpoint of an epoch
    /// that is no longer the vault's, whose key a promotion may have left with no one, the signer in force authorizes
    /// it instead. It posts no bond, so one account pays only gas for any number of challenges of its checkpoints: the
    /// named member's self-bond, which a strike slashes, stands behind it.
    /// @return game The defence's game.
    /// @dev Reverts `NotAuthorized` unless one whole pair signs: the challenged checkpoint's epoch's, or, that epoch
    /// ended, the vault's signer in force's, not retired, each its address recovered from the ECDSA half and its key
    /// accepting the ML-DSA-65 half through the vault's PQ verifier, read by the epoch so a checkpoint posted again at
    /// the seq authorizes nothing here, and an epoch in force that kept the challenged one's address with another key
    /// authorizes under its own; and `SlotTaken` once the slot is.
    function defendReserved(uint256 id, bytes calldata signature, bytes calldata pqSignature)
        external
        returns (uint256 game)
    {
        Challenge storage c = _openChallenge(id);
        if (c.defences & 1 != 0) revert SlotTaken(id, RESERVED);
        bytes32 digest = reservedDigest(id, msg.sender);
        address signer = ECDSA.recover(digest, signature);
        if (!_signs(c.epoch, signer, digest, pqSignature)) {
            // A checkpoint of an epoch a promotion or a rotation ended: its key may be gone, so the signer in force
            // authorizes its reserved defence.
            uint64 epoch = vault.signerEpoch();
            if (epoch == c.epoch || signer != vault.checkpointSigner() || !_signs(epoch, signer, digest, pqSignature)) {
                revert NotAuthorized();
            }
        }
        return _defend(id, c, RESERVED, 0);
    }

    /// @dev Whether `signer`, recovered from a digest's ECDSA half, and `pqSignature` are signer epoch `epoch`'s pair's
    /// signatures over `digest`.
    function _signs(uint64 epoch, address signer, bytes32 digest, bytes calldata pqSignature)
        private
        view
        returns (bool)
    {
        return signer == vault.signerAtEpoch(epoch)
            && PqCheck.accepts(vault.pqVerifier(), vault.signerPqAtEpoch(epoch), digest, pqSignature);
    }

    /// @notice The digest the checkpoint's signer signs to authorize `defender` in challenge `id`'s reserved defence:
    /// keccak of `engine.replay-defence.v1`, the chain id, the vault, this game, the challenge and the defender.
    function reservedDigest(uint256 id, address defender) public view returns (bytes32) {
        return keccak256(
            abi.encodePacked(
                "engine.replay-defence.v1", uint64(block.chainid), address(vault), address(this), id, defender
            )
        );
    }

    /// @notice The defender of `game` posts its claims at the points between the agreed point and the disputed one
    /// (`points`), all but the two ends.
    /// @dev Reverts unless it is the defender's move in a dissection and the move is not past due, and `ClaimCount` for
    /// another number of claims.
    function post(uint256 game, Claim[] calldata claims) external {
        Game storage g = _move(game, false);
        if (g.stage != Stage.Commands && g.stage != Stage.Steps) revert WrongStage(game, g.stage);
        _post(game, g, claims);
    }

    /// @notice The challenger of `game` answers the defender's claims, given again, with its own, and the game keeps
    /// the first sub-interval where they part. Its first answer inside the command also names HALT's digest `halt`, which
    /// must extend the agreed prefix to the one it claimed after the command; otherwise `halt` is ignored.
    /// @dev Reverts unless it is the challenger's move and not past due, `PostedMismatch` unless `theirs` hashes to the
    /// defender's pending claims, `ClaimCount` unless `mine` is as long, and `HaltMismatch` for a digest that does not
    /// extend the prefix.
    function answer(uint256 game, Claim[] calldata theirs, Claim[] calldata mine, bytes32 halt) external {
        Game storage g = _move(game, true);
        if (keccak256(abi.encode(theirs)) != g.posted) revert PostedMismatch(game);
        if (mine.length != theirs.length) revert ClaimCount(theirs.length, mine.length);
        if (g.stage == Stage.Steps && !g.challengerHalted) {
            if (_extend(g.prefixBefore, halt) != g.challengerClaim.second) revert HaltMismatch(game);
            (g.challengerClaim.second, g.challengerHalted) = (halt, true);
            emit HaltNamed(game, halt);
        }
        uint256 parts = theirs.length + 1;
        uint256 part = 1;
        while (part < parts && _same(theirs[part - 1], mine[part - 1])) ++part;
        (uint64 lo, uint64 hi) = (g.lo, g.hi);
        (g.lo, g.hi) = (_point(lo, hi, parts, part - 1), _point(lo, hi, parts, part));
        if (part > 1) g.agreed = theirs[part - 2];
        if (part < parts) (g.defenderClaim, g.challengerClaim, g.atTop) = (theirs[part - 1], mine[part - 1], false);
        g.challengerToMove = false;
        g.due = uint64(block.timestamp) + moveTime;
        emit Narrowed(game, g.lo, g.hi, mine);
        if (g.hi - g.lo == 1) g.stage = g.stage == Stage.Commands ? Stage.Opening : Stage.Lists;
    }

    /// @notice With one command left, the defender of `game` posts its I, the command's stamp, its seal and HALT's digest
    /// d, which must extend the agreed prefix to the one it claimed after the command, and its first claims inside the
    /// command. A command longer than Availability's `MAX_COMMAND_BYTES`, or a seal longer than its `MAX_SEAL_BYTES`,
    /// loses the game, as Availability could publish neither.
    /// @dev Reverts unless it is the defender's move at `Opening` and not past due, `InvalidInput` for I of no bytes or
    /// a seal of none, `HaltMismatch` for a digest that does not extend the prefix, and `ClaimCount` for other than 15
    /// claims.
    function open(uint256 game, Opening calldata opening, Claim[] calldata claims) external {
        Game storage g = _move(game, false);
        if (g.stage != Stage.Opening) revert WrongStage(game, g.stage);
        if (opening.inputLength == 0 || opening.seal.length == 0) revert InvalidInput(game);
        if (
            opening.inputLength > availability.MAX_COMMAND_BYTES()
                || opening.seal.length > availability.MAX_SEAL_BYTES()
        ) {
            _end(game, Outcome.ChallengerWon);
            return;
        }
        bytes32 prefixBefore = g.agreed.second;
        if (_extend(prefixBefore, opening.halt) != g.defenderClaim.second) revert HaltMismatch(game);
        g.commandSeq = g.hi - 1;
        g.prefixBefore = prefixBefore;
        g.defenderPrefix = g.defenderClaim.second;
        g.inputRoot = opening.inputRoot;
        g.inputLength = opening.inputLength;
        g.inputSeal = keccak256(opening.seal);
        g.sealLength = uint32(opening.seal.length);
        g.stamp = opening.stamp;
        g.agreed.second = init.hash(g.commandSeq, opening.stamp, opening.inputRoot, opening.inputLength, g.inputSeal);
        g.defenderClaim.second = opening.halt;
        (g.lo, g.hi, g.atTop, g.stage) = (0, uint64(1) << (4 * uint256(horizonLevels)), true, Stage.Steps);
        emit InputPosted(
            game, g.commandSeq, opening.inputRoot, opening.inputLength, opening.stamp, opening.seal, opening.halt
        );
        _post(game, g, claims);
    }

    /// @notice A side of `game` posts the addresses and keys the last micro-step reads, `entries` as the guest reads a
    /// list, once, within the list move's time. Both posted, proving opens at once.
    /// @dev Reverts `ListTooLong` for a list of more than `maxListWeight` entries: the top-level elements of the JSON
    /// array `entries` holds, `[{"account":"0x…"},{"key":{"collection":"…","key":"…"}}]`, which `_entriesOf` counts.
    function list(uint256 game, bytes calldata entries) external {
        Game storage g = _playing(game);
        if (g.stage != Stage.Lists) revert WrongStage(game, g.stage);
        if (g.suspended) revert Suspended(game);
        if (block.timestamp >= g.due) revert MoveDue(game, g.due);
        uint256 count = _entriesOf(entries);
        if (count > maxListWeight) revert ListTooLong(game, count);
        if (msg.sender == challenges[game / SLOTS].challenger) {
            if (g.challengerListed) revert AlreadyListed(game);
            (g.challengerList, g.challengerListed) = (keccak256(entries), true);
        } else if (msg.sender == g.defender) {
            if (g.defenderListed) revert AlreadyListed(game);
            (g.defenderList, g.defenderListed) = (keccak256(entries), true);
        } else {
            revert NotYourMove(game);
        }
        emit Listed(game, msg.sender, entries);
        if (g.defenderListed && g.challengerListed) _openProving(g, uint64(block.timestamp));
    }

    /// @notice What a proof of `game`'s last micro-step must name, for the proofs contract to check a statement against,
    /// opening proving once the lists' time has passed: the challenge's release, the step, I, the agreed claim before
    /// the step, the two lists' hashes as posted, each of no bytes for a side that posted none, and when proving opened.
    /// @dev Reverts `WrongStage` unless the game is proving.
    function proofTerms(uint256 game) external returns (StepStatement memory terms, uint64 provingFrom) {
        Game storage g = _playing(game);
        _proving(game, g);
        terms.chainId = uint64(block.chainid);
        terms.vault = address(vault);
        terms.game = address(this);
        terms.release = challenges[game / SLOTS].release;
        terms.step = g.lo;
        (terms.inputRoot, terms.inputLength, terms.inputSeal) = (g.inputRoot, g.inputLength, g.inputSeal);
        (terms.preRoot, terms.preContinuation) = (g.agreed.root, g.agreed.second);
        terms.firstList = _listOf(g.defenderListed, g.defenderList);
        terms.secondList = _listOf(g.challengerListed, g.challengerList);
        provingFrom = g.provingFrom;
    }

    /// @notice Ends `game` by a verified proof's `statement`, which the proofs contract checked: a malformed command
    /// loses for the defender, who posted I; a list over `maxListWeight` loses for its side, both for both; otherwise the
    /// side whose claim after the step is the proof's wins, and neither's loses for both. Only the proofs contract calls
    /// it.
    function conclude(uint256 game, StepStatement calldata statement) external {
        if (msg.sender != address(proofs)) revert NotProofs();
        Game storage g = _playing(game);
        if (g.stage != Stage.Proving) revert WrongStage(game, g.stage);
        _end(game, _verdict(g, statement));
    }

    /// @dev The top-level elements of the JSON array `entries` holds, scanned byte by byte keeping the nesting depth and
    /// skipping strings with their escapes, so a comma or bracket inside a string or a nested value counts nothing.
    /// Bytes that do not open with an array, after any whitespace, list nothing, as the guest reads them, and so do an
    /// empty array and no bytes; the scan stops where the array closes.
    function _entriesOf(bytes calldata entries) private pure returns (uint256 count) {
        assembly ("memory-safe") {
            let cursor := entries.offset
            let end := add(cursor, entries.length)
            let depth := 0
            let seen := 0
            for {} lt(cursor, end) { cursor := add(cursor, 1) } {
                let b := byte(0, calldataload(cursor))
                // Whitespace: tab, line feed, carriage return and space, one bit each.
                if and(shl(b, 1), 0x100002600) { continue }
                if iszero(depth) {
                    // Anything but an array lists nothing.
                    if iszero(eq(b, 0x5b)) { break }
                    depth := 1
                    continue
                }
                if eq(b, 0x22) {
                    // A string runs to its closing quote, a backslash escaping the byte after it.
                    seen := 1
                    for { cursor := add(cursor, 1) } lt(cursor, end) { cursor := add(cursor, 1) } {
                        let c := byte(0, calldataload(cursor))
                        if eq(c, 0x22) { break }
                        if eq(c, 0x5c) { cursor := add(cursor, 1) }
                    }
                    continue
                }
                // A closing bracket or brace.
                if or(eq(b, 0x5d), eq(b, 0x7d)) {
                    depth := sub(depth, 1)
                    if iszero(depth) { break }
                    continue
                }
                seen := 1
                if or(eq(b, 0x5b), eq(b, 0x7b)) {
                    depth := add(depth, 1)
                    continue
                }
                if and(eq(b, 0x2c), eq(depth, 1)) { count := add(count, 1) }
            }
            count := add(count, seen)
        }
    }

    /// @dev Challenge `id`, open and inside its defences' time.
    function _openChallenge(uint256 id) private view returns (Challenge storage c) {
        c = challenges[id];
        if (c.status != Status.Open) revert NotOpen(id);
        if (block.timestamp >= uint256(c.openedAt) + moveTime) revert DefencesClosed(id);
    }

    /// @dev Opens challenge `id`'s defence in `slot`, taking the replay bond in force from the caller. Reverts
    /// `BondAboveMax` when that bond is above `maxBond`.
    function _defend(uint256 id, Challenge storage c, uint256 slot, uint256 maxBond) private returns (uint256 game) {
        game = gameOf(id, slot);
        // The reserved defence posts no bond: the named member's self-bond, which a strike slashes, stands behind it.
        uint256 amount = slot == RESERVED ? 0 : escrow.bondOf(BondEscrow.Kind.Replay);
        if (amount > maxBond) revert BondAboveMax(amount, maxBond);
        if (amount != 0) usdc.safeTransferFrom(msg.sender, address(this), amount);
        c.defences |= uint8(1 << slot);
        ++c.live;
        Game storage g = games[game];
        uint64 end = c.seq + 1;
        (g.defender, g.bond, g.lo, g.hi, g.due) = (msg.sender, amount, c.start, end, c.openedAt + moveTime);
        g.stage = end - c.start == 1 ? Stage.Opening : Stage.Commands;
        (g.agreed, g.defenderClaim, g.challengerClaim, g.atTop) = (c.origin, Claim(c.root, c.prefix), c.claim, true);
        emit Defended(id, game, msg.sender, amount);
    }

    /// @dev `game`, whose move it is for the challenger when `challenger`, else the defender, from the caller, not
    /// suspended or past due.
    function _move(uint256 game, bool challenger) private view returns (Game storage g) {
        g = _playing(game);
        address mover = challenger ? challenges[game / SLOTS].challenger : g.defender;
        if (msg.sender != mover || g.challengerToMove != challenger) revert NotYourMove(game);
        if (g.suspended) revert Suspended(game);
        if (block.timestamp >= g.due) revert MoveDue(game, g.due);
    }

    /// @dev Records the defender's `claims` for `game`'s next round.
    function _post(uint256 game, Game storage g, Claim[] calldata claims) private {
        uint256 parts = _parts(g.lo, g.hi);
        if (claims.length != parts - 1) revert ClaimCount(parts - 1, claims.length);
        g.posted = keccak256(abi.encode(claims));
        g.challengerToMove = true;
        g.due = uint64(block.timestamp) + moveTime;
        emit ClaimsPosted(game, g.lo, g.hi, claims);
    }

    /// @dev The outcome a verified `statement` gives `g`.
    function _verdict(Game storage g, StepStatement calldata statement) private view returns (Outcome) {
        if (statement.malformed) return Outcome.ChallengerWon;
        bool defenderOver = statement.firstWeight > maxListWeight;
        bool challengerOver = statement.secondWeight > maxListWeight;
        if (defenderOver || challengerOver) {
            if (defenderOver && challengerOver) return Outcome.BothLost;
            return defenderOver ? Outcome.ChallengerWon : Outcome.DefenderWon;
        }
        Claim memory post_ = g.atTop
            ? Claim(statement.postRoot, statement.postHalt)
            : Claim(statement.postRoot, statement.postContinuation);
        // A halted claim at the top needs a halted proof.
        if (g.atTop && statement.postHalt == 0) return Outcome.BothLost;
        if (_same(post_, g.defenderClaim)) return Outcome.DefenderWon;
        if (_same(post_, g.challengerClaim)) return Outcome.ChallengerWon;
        return Outcome.BothLost;
    }
}
