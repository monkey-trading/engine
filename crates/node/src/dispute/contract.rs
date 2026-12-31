//! The replay dispute game's contracts as the node and the watcher call them, as `contracts/src/` declares them.
//! `ReplayDispute` is called with the calls it delegates to `ReplayDisputeExtension`, and those the extension delegates
//! to `ReplayDisputeTakeOver`. The module also declares `ReplayProofs`, the stand-in step verifier, and the step
//! statement that a proof makes public.

use alloy::primitives::B256;
use alloy::sol;
use alloy::sol_types::SolValue;
use engine_core::machine::{Claim, InputCommitment};

use crate::dispute::claims::CommandClaim;

sol! {
    #[derive(Debug, Default, PartialEq, Eq)]
    struct GameClaim {
        bytes32 root;
        bytes32 second;
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Opening {
        bytes32 inputRoot;
        uint64 inputLength;
        uint64 stamp;
        bytes seal;
        bytes32 halt;
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct ChallengeState {
        address challenger;
        uint64 seq;
        uint8 status;
        uint8 defences;
        uint8 live;
        bool inconclusive;
        uint64 postedAt;
        uint64 openedAt;
        uint64 epoch;
        uint64 turn;
        uint16 position;
        uint64 start;
        bytes32 release;
        bytes32 root;
        bytes32 prefix;
        uint256 bond;
        GameClaim origin;
        GameClaim claim;
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct GameHead {
        address defender;
        uint8 stage;
        uint8 outcome;
        bool challengerToMove;
        bool suspended;
        bool requested;
        bool atTop;
        bool challengerHalted;
        bool defenderListed;
        bool challengerListed;
        uint64 lo;
        uint64 hi;
        uint64 due;
        uint64 remaining;
        uint64 stamp;
        uint64 inputLength;
        uint64 provingFrom;
        uint64 commandSeq;
        uint32 sealLength;
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct GameTail {
        bytes32 posted;
        GameClaim agreed;
        GameClaim defenderClaim;
        GameClaim challengerClaim;
        bytes32 inputRoot;
        bytes32 inputSeal;
        bytes32 prefixBefore;
        bytes32 defenderPrefix;
        bytes32 defenderList;
        bytes32 challengerList;
        uint256 bond;
        uint256 request;
        address requester;
        uint256 deposit;
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct StepStatement {
        uint64 chainId;
        address vault;
        address game;
        bytes32 release;
        uint64 step;
        bytes32 inputRoot;
        uint64 inputLength;
        bytes32 inputSeal;
        bytes32 preRoot;
        bytes32 preContinuation;
        bytes32 postRoot;
        bytes32 postContinuation;
        bytes32 firstList;
        bytes32 secondList;
        uint64 firstWeight;
        uint64 secondWeight;
        bytes32 postHalt;
        bool malformed;
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct CommandInput {
        bytes32 root;
        uint64 length;
        bytes32 seal;
        uint32 sealLength;
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct CommandRequest {
        address game;
        uint8 verdict;
        uint64 doneAt;
        address publisher;
        CommandInput input;
        bytes32 subject;
        uint256 calldataBytes;
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct ProofSession {
        uint256 game;
        address verifier;
        uint256 verifierSession;
        uint64 openedAt;
        bytes32 statement;
    }

    event Challenged(uint256 indexed id, uint64 indexed seq, address indexed challenger, GameClaim claim, uint256 bond);
    event Listed(uint256 indexed game, address indexed side, bytes entries);
    event ClaimsPosted(uint256 indexed game, uint64 lo, uint64 hi, GameClaim[] claims);
    event SessionOpened(
        uint256 indexed session, uint256 indexed game, bytes32 indexed statement, address verifier, uint256 verifierSession
    );

    function sessionCount() external view returns (uint256);
    function commandOf(uint256 id) external view returns (CommandRequest memory);

    function challengeCount() external view returns (uint256);
    function challengeOf(uint256 id) external view returns (ChallengeState memory);
    // `ReplayDisputeState.Game`, a static struct of more fields than a tuple here takes, encodes as these two in a row.
    function gameAt(uint256 game) external view returns (GameHead memory head, GameTail memory tail);
    function points(uint256 game) external view returns (uint64[] memory);
    function reservedDigest(uint256 id, address defender) external view returns (bytes32);
    function takeOverDigest(uint256 game, address from, address to) external view returns (bytes32);
    function takenOverAt(uint256 game) external view returns (uint64);
    function proofs() external view returns (address);
    function moveTime() external view returns (uint64);
    function proofWindow() external view returns (uint64);
    function sessionTime() external view returns (uint64);
    function horizonLevels() external view returns (uint8);
    function genesisRoot() external view returns (bytes32);
    function availability() external view returns (address);
    function escrow() external view returns (address);
    function claimable(address recipient) external view returns (uint256);

    function challenge(uint64 seq, uint64 epoch, uint64 postedAt, GameClaim claim, uint256 maxBond)
        external
        returns (uint256 id);
    function defend(uint256 id, uint64 seq, uint64 epoch, uint64 postedAt, uint256 maxBond)
        external
        returns (uint256 game);
    function defendReserved(uint256 id, bytes signature, bytes pqSignature) external returns (uint256 game);
    function takeOver(uint256 game, address to, bytes signature, bytes pqSignature) external;
    function post(uint256 game, GameClaim[] claims) external;
    function answer(uint256 game, GameClaim[] theirs, GameClaim[] mine, bytes32 halt) external;
    function open(uint256 game, Opening opening, GameClaim[] claims) external;
    function list(uint256 game, bytes entries) external;
    function request(uint256 game, uint256 maxDeposit) external;
    function resume(uint256 game) external;
    function timeout(uint256 game) external;
    function settle(uint256 id) external;
    function close(uint256 id) external;
    function claim(address recipient) external returns (uint256 amount);

    function openSession(uint256 game, bytes statement) external returns (uint256 session);
    function decide(uint256 session, bytes statement) external;
    function sessionOf(uint256 session) external view returns (ProofSession memory);
    function sessionCountOf(uint256 game, bytes32 statement) external view returns (uint256);
    function sessionAt(uint256 game, bytes32 statement, uint256 index) external view returns (uint256 session);
    function verifier() external view returns (address);

    function step(uint256 session, bytes signature) external;
    function proofDigest(uint256 session) external view returns (bytes32);
    function verified(uint256 session) external view returns (bool);

    function signerAtEpoch(uint64 epoch) external view returns (address);
    function signerEpoch() external view returns (uint64);
    function checkpointSigner() external view returns (address);
    function parentOf(uint64 seq) external view returns (bool hasParent, uint64 parentSeq, bytes32 parentPrefix);
    function checkpointRoots(uint64 seq) external view returns (bytes32);

    function bondOf(uint8 kind) external view returns (uint256);
    function approve(address spender, uint256 amount) external returns (bool);
    function allowance(address owner, address spender) external view returns (uint256);
}

/// A game's state, as `ReplayDisputeState.Game` holds it: its head's fields read through it, its tail's by `tail`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct GameState {
    pub head: GameHead,
    pub tail: GameTail,
}

impl std::ops::Deref for GameState {
    type Target = GameHead;

    fn deref(&self) -> &GameHead {
        &self.head
    }
}

impl From<gameAtReturn> for GameState {
    fn from(read: gameAtReturn) -> Self {
        Self { head: read.head, tail: read.tail }
    }
}

/// The game's stages, as `ReplayDisputeState.Stage` numbers them.
pub(crate) mod stage {
    pub const COMMANDS: u8 = 1;
    pub const OPENING: u8 = 2;
    pub const STEPS: u8 = 3;
    pub const LISTS: u8 = 4;
    pub const PROVING: u8 = 5;
    pub const OVER: u8 = 6;
}

/// A game's outcomes, as `ReplayDisputeState.Outcome` numbers them.
pub(crate) mod outcome {
    pub const CHALLENGER_WON: u8 = 1;
    pub const DEFENDER_WON: u8 = 2;
    pub const BOTH_LOST: u8 = 4;
}

/// Holds the numbers of the escrow's kinds of bond, as `BondEscrow.Kind` numbers them.
pub(crate) mod kind {
    /// The availability bond, which a request for a command's publication posts as its deposit.
    pub const AVAILABILITY: u8 = 0;
    /// The replay bond, which a challenge and an open defence post.
    pub const REPLAY: u8 = 2;
}

/// A challenge that is open: `ReplayDisputeState.Status.Open`.
pub(crate) const OPEN: u8 = 1;
/// The defence slots a challenge has, the reserved one first: `ReplayDisputeState.SLOTS`.
pub(crate) const SLOTS: u64 = 4;

impl From<CommandClaim> for GameClaim {
    fn from(claim: CommandClaim) -> Self {
        Self { root: claim.root, second: claim.prefix }
    }
}

impl From<Claim> for GameClaim {
    fn from(claim: Claim) -> Self {
        Self { root: claim.root, second: claim.continuation }
    }
}

/// What a step's proof makes public, from what the game names of the step and what the proof decides.
pub(crate) struct Statement {
    pub chain_id: u64,
    pub vault: alloy::primitives::Address,
    pub game: alloy::primitives::Address,
    pub release: B256,
    pub step: u64,
    pub input: InputCommitment,
    pub pre: Claim,
    pub post: Claim,
    pub lists: [B256; 2],
    pub weights: [u64; 2],
    pub halt: Option<B256>,
    /// Whether the command bytes I commits to are no command at the claim's seq and stamp, which zeroes the claim
    /// after, d and the weights.
    pub malformed: bool,
}

impl Statement {
    /// The statement's ABI encoding, `abi.encode(StepStatement)`, 576 bytes.
    pub(crate) fn encode(&self) -> Vec<u8> {
        StepStatement {
            chainId: self.chain_id,
            vault: self.vault,
            game: self.game,
            release: self.release,
            step: self.step,
            inputRoot: self.input.root,
            inputLength: self.input.len,
            inputSeal: self.input.seal.unwrap_or_default(),
            preRoot: self.pre.root,
            preContinuation: self.pre.continuation,
            postRoot: self.post.root,
            postContinuation: self.post.continuation,
            firstList: self.lists[0],
            secondList: self.lists[1],
            firstWeight: self.weights[0],
            secondWeight: self.weights[1],
            postHalt: self.halt.unwrap_or_default(),
            malformed: self.malformed,
        }
        .abi_encode()
    }
}
