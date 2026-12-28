// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IReleasePrograms} from "../IReleasePrograms.sol";
import {IStepVerifier} from "../IStepVerifier.sol";
import {CompressShape} from "./generated/CompressShape.sol";

/// @notice A run's phases, in the order its transcript passes them; `QUERIES` is the last.
library Sp1Phases {
    uint256 internal constant HEADER = 0;
    uint256 internal constant GKR = 1;
    uint256 internal constant ZEROCHECK = 2;
    uint256 internal constant JAGGED = 3;
    uint256 internal constant BASEFOLD = 4;
    uint256 internal constant QUERIES = 5;
}

/// @notice A stage of a run's transcript: given the state a run has reached and the next part of the proof, the
///         state after it. Stateless; it reverts on any check the part fails.
interface ISp1Stage {
    /// @return nextPhase The phase the next part continues in.
    /// @return nextState The run's state after the part.
    function step(bytes32 program, bytes32 statementDigest, bytes calldata state, bytes calldata part)
        external
        view
        returns (uint256 nextPhase, bytes memory nextState);
}

/// @notice The query stage: checks queries of a run whose transcript is complete.
interface ISp1QueryStage {
    function check(bytes calldata state, uint256[] calldata positions, bytes calldata openings) external view;
}

/// @title Sp1StepVerifier
/// @notice Verifies an SP1 6.10 compressed proof directly, with no pairing wrapper, across many transactions:
///         `SP1CompressedVerifier::verify_compressed_with_public_values` ported, its transcript split into parts
///         and its queries checked a few at a time.
/// @notice A session verifies a proof that `program` committed `publicValues`, the ABI encoding of a replay
///         dispute's `StepStatement`. `open` takes only a program the release record names for the statement's
///         release. Anyone then submits the session's parts: each transcript part advances a run from a state the
///         session has reached (`advance`), and once a run's transcript is complete, its queries are checked in any
///         order (`query`). The session verifies once any run has checked every query.
/// @notice A run's state rides in calldata; the session keeps only the keccak-256 of each state it has reached, so
///         runs branch: a part that advances a state never touches another run's. Whoever submits a bogus part
///         starts a run of its own, which no valid proof completes, and an honest run goes on beside it.
/// @dev No admin and no upgrade. A state is `abi.encode(phase, state)`; the phases are this contract's.
contract Sp1StepVerifier is IStepVerifier {
    /// @notice The queries a run checks: `recursion_fri_config`'s, fewer than 256, so a word's bits count them.
    uint256 public constant NUM_QUERIES = CompressShape.NUM_QUERIES;
    /// @notice The bytes of a statement: `StepStatement`'s eighteen words.
    uint256 public constant STATEMENT_BYTES = 576;

    struct Session {
        address opener;
        bytes32 program;
        /// The SHA-256 of the statement, the proof's committed public values digest.
        bytes32 statementDigest;
        bool verified;
    }

    /// @notice The release record whose programs sessions open for.
    IReleasePrograms public immutable programs;
    ISp1Stage public immutable headerStage;
    ISp1Stage public immutable gkrStage;
    ISp1Stage public immutable zerocheckStage;
    ISp1Stage public immutable jaggedStage;
    ISp1Stage public immutable basefoldStage;
    ISp1QueryStage public immutable queryStage;

    /// @notice The sessions opened so far; ids run from 1.
    uint256 public sessionCount;
    mapping(uint256 session => Session) public sessions;
    /// @notice Whether a session's runs have reached a state, by the keccak-256 of `abi.encode(phase, state)`.
    mapping(uint256 session => mapping(bytes32 state => bool)) public reached;
    /// @notice The queries a session's run has checked from a complete transcript's state, a bit each.
    mapping(uint256 session => mapping(bytes32 state => uint256 bits)) public queriesChecked;

    event Opened(uint256 indexed session, address indexed opener, bytes32 program, bytes32 statementDigest);
    /// @notice A run of `session` went from `from` to the state `phase` and `state` encode; the next part's
    ///         submitter passes them back.
    event Advanced(uint256 indexed session, bytes32 indexed from, bytes32 indexed to, uint256 phase, bytes state);
    event QueriesChecked(uint256 indexed session, bytes32 indexed state, uint256 bits);
    event Verified(uint256 indexed session, bytes32 indexed state);

    error StatementLength(uint256 length);
    error UnregisteredProgram(bytes32 release, bytes32 program);
    error UnknownSession(uint256 session);
    error StateNotReached(uint256 session, bytes32 state);
    error WrongPhase(uint256 phase);
    error QueryPosition(uint256 position);
    error NoCode(address account);

    constructor(IReleasePrograms programs_, ISp1Stage[5] memory stages, ISp1QueryStage queryStage_) {
        _needCode(address(programs_));
        for (uint256 i = 0; i < 5; ++i) {
            _needCode(address(stages[i]));
        }
        _needCode(address(queryStage_));
        programs = programs_;
        headerStage = stages[0];
        gkrStage = stages[1];
        zerocheckStage = stages[2];
        jaggedStage = stages[3];
        basefoldStage = stages[4];
        queryStage = queryStage_;
    }

    /// @inheritdoc IStepVerifier
    /// @dev Reverts `StatementLength` unless `publicValues` is a statement's 576 bytes, and `UnregisteredProgram`
    ///      unless the release record names `program`, which is not zero, for the statement's release, its fourth
    ///      word.
    function open(bytes32 program, bytes calldata publicValues) external returns (uint256 session) {
        if (publicValues.length != STATEMENT_BYTES) revert StatementLength(publicValues.length);
        bytes32 release = bytes32(publicValues[96:128]);
        if (program == 0 || programs.programOf(release) != program) revert UnregisteredProgram(release, program);
        session = ++sessionCount;
        bytes32 digest = sha256(publicValues);
        sessions[session] = Session(msg.sender, program, digest, false);
        reached[session][genesis()] = true;
        emit Opened(session, msg.sender, program, digest);
    }

    /// @inheritdoc IStepVerifier
    /// @dev Answers only the session's opener, as the interface keeps each caller to its own sessions: any other
    ///      caller reads false. The outcome itself is public, in `sessions` and the `Verified` event.
    function verified(uint256 session) external view returns (bool) {
        Session storage s = sessions[session];
        return s.verified && s.opener == msg.sender;
    }

    /// @notice The state every run starts from: the header phase, with nothing read.
    function genesis() public pure returns (bytes32) {
        return keccak256(abi.encode(Sp1Phases.HEADER, bytes("")));
    }

    /// @notice Advances a run of `session` from the state `phase` and `state` encode, which the session has
    ///         reached, by the transcript part `part`. Anyone may call it.
    /// @return to The hash of the state reached.
    function advance(uint256 session, uint256 phase, bytes calldata state, bytes calldata part)
        external
        returns (bytes32 to)
    {
        Session storage s = sessions[session];
        if (s.opener == address(0)) revert UnknownSession(session);
        bytes32 from = keccak256(abi.encode(phase, state));
        if (!reached[session][from]) revert StateNotReached(session, from);
        ISp1Stage stage = _stage(phase);
        (uint256 nextPhase, bytes memory nextState) = stage.step(s.program, s.statementDigest, state, part);
        to = keccak256(abi.encode(nextPhase, nextState));
        reached[session][to] = true;
        emit Advanced(session, from, to, nextPhase, nextState);
    }

    /// @notice Checks the queries at `positions` of a run of `session` whose transcript is complete in `state`,
    ///         from `openings`; once a run has checked all of them, the session is verified. Anyone may call it.
    function query(uint256 session, bytes calldata state, uint256[] calldata positions, bytes calldata openings)
        external
    {
        Session storage s = sessions[session];
        if (s.opener == address(0)) revert UnknownSession(session);
        bytes32 key = keccak256(abi.encode(Sp1Phases.QUERIES, state));
        if (!reached[session][key]) revert StateNotReached(session, key);
        uint256 bits = queriesChecked[session][key];
        for (uint256 i = 0; i < positions.length; ++i) {
            if (positions[i] >= NUM_QUERIES) revert QueryPosition(positions[i]);
            bits |= 1 << positions[i];
        }
        queryStage.check(state, positions, openings);
        queriesChecked[session][key] = bits;
        emit QueriesChecked(session, key, bits);
        if (bits == (1 << NUM_QUERIES) - 1 && !s.verified) {
            s.verified = true;
            emit Verified(session, key);
        }
    }

    function _stage(uint256 phase) private view returns (ISp1Stage) {
        if (phase == Sp1Phases.HEADER) return headerStage;
        if (phase == Sp1Phases.GKR) return gkrStage;
        if (phase == Sp1Phases.ZEROCHECK) return zerocheckStage;
        if (phase == Sp1Phases.JAGGED) return jaggedStage;
        if (phase == Sp1Phases.BASEFOLD) return basefoldStage;
        revert WrongPhase(phase);
    }

    function _needCode(address account) private view {
        if (account.code.length == 0) revert NoCode(account);
    }
}
