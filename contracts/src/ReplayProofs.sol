// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IReleasePrograms} from "./IReleasePrograms.sol";
import {IStepVerifier, StepStatement} from "./IStepVerifier.sol";
import {ReplayDispute} from "./ReplayDispute.sol";
import {Vault} from "./Vault.sol";

/// @title ReplayProofs
/// @notice The proofs of a replay dispute game's last micro-steps. Once a game's lists are in, anyone opens a
/// verification session within its proof window (`openSession`), naming the statement the proof commits: it must name
/// what the game holds of the step (`ReplayDispute.proofTerms`), and the session binds it and the program recorded for
/// the challenge's release, the vault's current one when the checkpoint was posted, with the verifier the vault's
/// timelock names. A session decides its game once its
/// verifier has verified the proof, within `sessionTime` of its opening (`decide`): sessions run at once, and the first
/// to decide does.
/// @notice A session keeps the verifier it was opened with, so the timelock naming another one never decides a session
/// opened under an earlier one. Each game's sessions are listed by the keccak256 of the statement they bind, oldest
/// first (`sessionAt`): a prover reads only its own statement's sessions, and any live one of them serves, as every one
/// proves the same statement. Sessions of other statements, however many, never stand before it.
/// @dev The game deploys it and is its only caller of note: `decide` ends a game only through `ReplayDispute.conclude`.
/// No admin but the vault's timelock, which names the verifier and the program record; zero until it does, which leaves
/// every game without a proof, so inconclusive.
contract ReplayProofs {
    /// @notice A session: the game it proves a step of, the verifier it was opened with and its id there, when it opened,
    /// and the statement's hash.
    struct Session {
        uint256 game;
        IStepVerifier verifier;
        uint256 verifierSession;
        uint64 openedAt;
        bytes32 statement;
    }

    /// @notice The game whose steps are proven.
    ReplayDispute public immutable game;
    Vault public immutable vault;
    /// @notice The record of each release's guest program; zero until the vault's timelock names it.
    IReleasePrograms public programs;
    /// @notice The verifier sessions open with; zero until the vault's timelock names one.
    IStepVerifier public verifier;
    /// @notice The sessions opened so far; ids run from 1.
    uint256 public sessionCount;
    mapping(uint256 session => Session) private sessions;
    mapping(uint256 game => mapping(bytes32 statement => uint256[] ids)) private statementSessions;

    /// @notice Session `session` opened for `game` with `verifier` as its session `verifierSession`, binding the
    /// statement whose keccak256 is `statement`.
    event SessionOpened(
        uint256 indexed session,
        uint256 indexed game,
        bytes32 indexed statement,
        IStepVerifier verifier,
        uint256 verifierSession
    );
    event SessionDecided(uint256 indexed session, uint256 indexed game);
    event VerifierSet(IStepVerifier verifier);
    event ProgramsSet(IReleasePrograms programs);

    error NotGovernance();
    error ProofWindowClosed(uint256 game, uint256 closedAt);
    error NoVerifier();
    error NoPrograms();
    error NoProgram(bytes32 release);
    error StatementMismatch(uint256 game);
    error UnknownSession(uint256 session);
    error SessionExpired(uint256 session, uint256 expiredAt);
    error NotVerified(uint256 session);

    /// @param vault_ The vault whose timelock names the verifier and the program record.
    constructor(Vault vault_) {
        game = ReplayDispute(msg.sender);
        vault = vault_;
    }

    /// @notice Opens a session to verify a proof of `game_`'s last micro-step, binding `statement`, the ABI-encoded
    /// `StepStatement` the proof commits, and the program the challenge's release records. Anyone may call it within
    /// the game's proof window. The statement must name this deployment, the challenge's release, the step, I, the
    /// agreed claim before the step and the two lists as posted.
    /// @return session The session's id.
    /// @dev Reverts as `ReplayDispute.proofTerms` unless the game is proving, `ProofWindowClosed` past its window,
    /// `StatementMismatch` for a statement that names anything else, `NoVerifier` and `NoPrograms` before the timelock
    /// names each, and `NoProgram` for a release the record names none for.
    function openSession(uint256 game_, bytes calldata statement) external returns (uint256 session) {
        (StepStatement memory terms, uint64 provingFrom) = game.proofTerms(game_);
        uint256 closesAt = uint256(provingFrom) + game.proofWindow();
        if (block.timestamp >= closesAt) revert ProofWindowClosed(game_, closesAt);
        StepStatement memory s = abi.decode(statement, (StepStatement));
        if (keccak256(abi.encode(_binding(s))) != keccak256(abi.encode(_binding(terms)))) {
            revert StatementMismatch(game_);
        }
        IStepVerifier verifier_ = verifier;
        if (address(verifier_) == address(0)) revert NoVerifier();
        IReleasePrograms programs_ = programs;
        if (address(programs_) == address(0)) revert NoPrograms();
        bytes32 program = programs_.programOf(terms.release);
        if (program == 0) revert NoProgram(terms.release);
        uint256 verifierSession = verifier_.open(program, statement);
        session = ++sessionCount;
        bytes32 bound = keccak256(statement);
        sessions[session] = Session(game_, verifier_, verifierSession, uint64(block.timestamp), bound);
        statementSessions[game_][bound].push(session);
        emit SessionOpened(session, game_, bound, verifier_, verifierSession);
    }

    /// @notice Decides session `session`'s game by its proof of `statement`, once its verifier has verified it and within
    /// the session's time (`ReplayDispute.conclude`). Anyone may call it.
    /// @dev Reverts `UnknownSession`, `SessionExpired` past the session's time, `StatementMismatch` for another
    /// statement, `NotVerified` until the session's verifier has verified the proof, and as `ReplayDispute.conclude`
    /// once its game has ended.
    function decide(uint256 session, bytes calldata statement) external {
        Session memory s = sessions[session];
        if (s.openedAt == 0) revert UnknownSession(session);
        uint256 expiresAt = uint256(s.openedAt) + game.sessionTime();
        if (block.timestamp >= expiresAt) revert SessionExpired(session, expiresAt);
        if (keccak256(statement) != s.statement) revert StatementMismatch(s.game);
        if (!s.verifier.verified(s.verifierSession)) revert NotVerified(session);
        emit SessionDecided(session, s.game);
        game.conclude(s.game, abi.decode(statement, (StepStatement)));
    }

    /// @notice Names the verifier sessions open with from now; each session keeps the one it opened with. Only the
    /// vault's timelock calls it.
    function setVerifier(IStepVerifier verifier_) external {
        if (msg.sender != address(vault.governance())) revert NotGovernance();
        verifier = verifier_;
        emit VerifierSet(verifier_);
    }

    /// @notice Names the record of each release's guest program, the registry's once it is deployed. Only the vault's
    /// timelock calls it.
    function setPrograms(IReleasePrograms programs_) external {
        if (msg.sender != address(vault.governance())) revert NotGovernance();
        programs = programs_;
        emit ProgramsSet(programs_);
    }

    /// @notice Session `session`.
    function sessionOf(uint256 session) external view returns (Session memory) {
        return sessions[session];
    }

    /// @notice How many sessions have opened for game `game_` binding the statement whose keccak256 is `statement`.
    function sessionCountOf(uint256 game_, bytes32 statement) external view returns (uint256) {
        return statementSessions[game_][statement].length;
    }

    /// @notice The id of the session opened `index`th for game `game_` binding the statement whose keccak256 is
    /// `statement`, oldest first.
    /// @dev Reverts with a panic for an index of `sessionCountOf(game_, statement)` or more.
    function sessionAt(uint256 game_, bytes32 statement, uint256 index) external view returns (uint256 session) {
        return statementSessions[game_][statement][index];
    }

    /// @dev What a statement names of its step, which must be the game's: its first ten words and its lists, without the
    /// claim after the step, the weights, HALT's digest or the malformed flag, which the proof decides.
    function _binding(StepStatement memory s) private pure returns (bytes32[12] memory b) {
        b[0] = bytes32(uint256(s.chainId));
        b[1] = bytes32(uint256(uint160(s.vault)));
        b[2] = bytes32(uint256(uint160(s.game)));
        b[3] = s.release;
        b[4] = bytes32(uint256(s.step));
        b[5] = s.inputRoot;
        b[6] = bytes32(uint256(s.inputLength));
        b[7] = s.inputSeal;
        b[8] = s.preRoot;
        b[9] = s.preContinuation;
        b[10] = s.firstList;
        b[11] = s.secondList;
    }
}
