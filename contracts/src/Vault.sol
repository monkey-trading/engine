// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";
import {ReentrancyGuardTransient} from "@openzeppelin-contracts/utils/ReentrancyGuardTransient.sol";
import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";
import {MessageHashUtils} from "@openzeppelin-contracts/utils/cryptography/MessageHashUtils.sol";
import {TimelockController} from "@openzeppelin-contracts/governance/TimelockController.sol";
import {Math} from "@openzeppelin-contracts/utils/math/Math.sol";

import {CheckpointStore} from "./CheckpointStore.sol";
import {DepositInputs} from "./DepositInputs.sol";
import {ExitVerifier, HELD_DEPOSIT_LEAF, PENDING_DEPOSIT_LEAF} from "./ExitVerifier.sol";
import {OperatorRegistry} from "./OperatorRegistry.sol";
import {PqVerifier} from "./PqVerifier.sol";

// The keccak-256 of the exit verifier's blueprint: the byte 0xfe, which keeps it from running, then `ExitVerifier`'s
// creation code. The vault creates its exit verifier from the blueprint's code, so this hash fixes the verifier's
// code. `test/ExitVerifierBlueprint.t.sol` holds it to the build.
bytes32 constant EXIT_VERIFIER_BLUEPRINT_CODEHASH = 0x2bb1aada6ebef79f84c82370e987414b2273d9009346a709733394f9bb95d610;

/// @title Vault
/// @notice Holds the engine's USDC collateral. The chain handles custody only: the engine credits
/// each deposit event once it is final, keyed by transaction hash and log index.
/// @notice Every deposit is also counted and hashed with the time it was made, in the `DepositInputs`
/// the vault deploys, so a checkpoint's claim about which deposits its state consumed can be checked
/// against the vault's own records (`InputProof`).
/// @notice A trading account must be able to sign the engine's EIP-712 requests with its own key:
/// the engine accepts no contract signatures. A contract wallet funds a key that signs for it
/// through `depositFor`; a balance credited to a contract account can be recovered only through
/// the exit (#48).
/// @notice Checkpoints: the vault's `CheckpointStore`, which it deploys, records the enclave's signed
/// checkpoints against the vault's signer, signer epoch and exit; the vault reads every root it pays,
/// claims and exits against from there. Nothing proven against a checkpoint pays until it is settled: the
/// store's challenge window from its posting has passed and no challenge holds it or an earlier checkpoint
/// (`CheckpointHolds`). Withdrawals and distribution claims against young checkpoints are capped together
/// (`CheckpointStore.spend`).
/// @notice MONKEY emissions are minted by `MonkeyMinter`, against the roots `claimRoot` gives it.
/// @notice Distributions: each epoch the engine sets aside house NAV above the liquidity floor for
/// stakers; the vault pays an account the USDC its cumulative distribution, proven against a recorded
/// checkpoint root of the signer epoch in force, adds to what it was already paid.
/// @notice A distribution only grows from one checkpoint to the next, and each claim pays what the
/// proven amount adds to what was already paid, so an older root pays no more than was due at it and
/// a later root pays the rest.
/// @notice Exit: once the latest checkpoint whose challenge window has passed was posted `exitPeriod`
/// ago, anyone may start the exit, which permanently ends signed withdrawals, checkpoints, deposits and
/// distribution claims, and freezes the latest settled checkpoint as the exit's, which no challenge holds. For
/// `claimWindow`, accounts register what its root proves them owed: their equity at its marks, their unpaid
/// approvals and queued requests, and, ranked behind those, their unpaid
/// distributions. Then what the vault holds beyond the refunds it owes and the held principal it keeps
/// pays client claims first, then distribution claims, each at most in full and pro rata if it falls short, and the
/// timelock may release the rest. Deposits
/// the root does not hold, or holds pending, are refunded to their payers. Neither pause nor the
/// signer epoch applies to the exit.
/// @notice Each signer epoch's signer is a pair: the enclave's address and the PQ key id of its ML-DSA-65
/// key, keccak256 of the public key. A checkpoint or withdrawal carries both signatures over its digest,
/// ECDSA's checked first and then the ML-DSA one through `pqVerifier`. Every epoch holds a key, a promoted
/// standby key's pair included, and none accepts ECDSA alone.
/// @dev The attested signer authorizes checkpoints, withdrawals, and distribution claims; the
/// deployment's multisig controls signer rotation and pauses through its timelock, and as the
/// guardian may pause withdrawals for a week or retire the signer without the timelock's delay;
/// the timelock also names the enclave release that holds the signer's key, and the `PqVerifier`.
/// This contract is not upgradeable. Every entry point that moves tokens is non-reentrant.
contract Vault is ReentrancyGuardTransient {
    using SafeERC20 for IERC20;

    struct Withdrawal {
        address account;
        uint256 amount;
        uint64 nonce;
        uint64 approvedSeq;
        uint64 signerEpoch;
        uint64 issuedAt;
        uint64 expiresAt;
    }

    bytes32 public constant WITHDRAWAL_TYPEHASH = keccak256(
        "Withdrawal(address account,uint256 amount,uint64 nonce,uint64 approvedSeq,uint64 signerEpoch,uint64 issuedAt,uint64 expiresAt)"
    );
    /// @dev The EIP-712 domain's type hash and its name and version, `EngineWithdrawal` and `1`.
    bytes32 private constant DOMAIN_TYPEHASH =
        keccak256("EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)");
    bytes32 private constant DOMAIN_NAME = keccak256("EngineWithdrawal");
    bytes32 private constant DOMAIN_VERSION = keccak256("1");

    /// @notice How long a withdrawal authorization lasts, in seconds. The value is 86,400 seconds, one day.
    /// `withdraw` requires `expiresAt` to be exactly this long after `issuedAt`.
    uint256 public constant WITHDRAWAL_LIFETIME = 86400;

    /// @notice How long a guardian pause holds withdrawals; the timelock renews it by pausing them
    /// itself.
    uint256 public constant GUARDIAN_PAUSE = 7 days;

    /// @notice Smallest single deposit in USDC base units: 10 USDC. Every deposit becomes a
    /// permanent entry in the engine's state, so a floor makes each one cost locked capital, not
    /// only gas.
    uint256 public constant MIN_DEPOSIT = 1e7;

    /// @notice Largest single deposit in USDC base units: 1e9 USDC, the engine's input bound.
    uint256 public constant MAX_DEPOSIT = 1e15;

    /// @notice The most deposit ids below the exit cursor the terms may name as gaps, which bounds
    /// the gas the exit's refund accounting spends on them; the engine names the lowest.
    uint256 public constant MAX_EXIT_GAPS = 64;

    /// @notice The first byte of a withdrawal approval leaf's key in the engine's state tree.
    uint8 private constant APPROVAL_LEAF = 32;
    /// @notice The first byte of a distribution leaf's key in the engine's state tree.
    uint8 private constant DISTRIBUTION_LEAF = 13;

    /// @notice One USDC base unit in the engine's nine-decimal raw units.
    int256 private constant USDC_UNIT = 1e3;

    /// @notice The exit's timings, in seconds, which the constructor takes together: a static triple, it encodes as
    /// three arguments in a row.
    /// @param exitPeriod From the posting of the latest checkpoint past its challenge window before the exit may
    /// start; longer than the timelock's delay, so governance can install a new signer first, and than the window.
    /// @param claimWindow During which exit claims register.
    /// @param staleAfter Without a checkpoint before deposits are refused, at most `exitPeriod`.
    struct ExitTimes {
        uint64 exitPeriod;
        uint64 claimWindow;
        uint64 staleAfter;
    }

    /// @notice A deposit's funding caller and the USDC base units it brought in; a booked surplus
    /// has no caller.
    struct DepositRecord {
        address payer;
        uint96 amount;
    }

    /// @notice The collateral token: USDC, 6 decimals.
    IERC20 public immutable usdc;
    /// @dev The EIP-712 domain separator for the chain the vault was deployed on, and that chain's id: a fork's
    /// chain separates its own (`_domainSeparator`).
    bytes32 private immutable domainSeparator;
    uint256 private immutable deployedChainId;

    /// @notice USDC base units paid to each account so far against its distribution.
    mapping(address account => uint256 claimed) public distributionsClaimed;

    /// @notice USDC base units paid out in distributions so far; the node's checkpoint
    /// reconciliation adds it to the vault's balance against the engine's ledger.
    uint256 public distributionsPaid;

    /// @notice Deposits accepted so far, trader and house alike; the next deposit's id.
    uint256 public depositCount;
    /// @notice USDC base units paid by signed withdrawals so far. It moves with the nonce, the
    /// transfer and `WithdrawalPaid`, never on a reverted claim; the node's checkpoint reconciliation
    /// reads it with the balance and the nonces at one finalized block.
    uint256 public totalWithdrawn;
    /// @notice USDC base units received across every deposit, house deposits and booked surpluses
    /// included.
    uint256 public totalDeposited;
    /// @notice `totalDeposited` just after deposit `id`, so a ledger that has credited deposits
    /// `0..=id` can be compared with exactly those deposits.
    mapping(uint256 id => uint256 total) public depositedThrough;

    /// @notice Authorized enclave address, provisioned after verifying its attestation.
    address public checkpointSigner;
    uint64 public signerEpoch = 1;
    /// @notice The signer epoch whose signer a strike last retired (`retireSigner`), zero while none has: while it is the
    /// epoch in force, the schedule's promotion installs a signer though the signer is retired.
    uint64 public struckEpoch;
    /// @notice Historical signer identity for replay; custody still requires the current signer.
    mapping(uint64 epoch => address signer) public signerAtEpoch;
    /// @notice Each epoch's PQ key id, keccak256 of its signer's ML-DSA-65 public key.
    mapping(uint64 epoch => bytes32 keyId) public signerPqAtEpoch;
    /// @notice The ML-DSA-65 verifier, which only the timelock repoints.
    PqVerifier public pqVerifier;
    /// @notice The block time of the last signer change: deployment, `setSigner` or `promoteSigner`.
    /// The schedule's count of missed heartbeats starts again at its slot.
    uint64 public signerSince;
    /// @notice Every address ever installed as the signer, which the schedule never promotes.
    mapping(address signer => bool installed) public wasSigner;
    /// @notice Generations handed out so far: each `setCurrentRelease`, each `syncRelease` that folds
    /// a change, and each turn generation the registry's schedule reserves takes the next, so none
    /// is handed out twice.
    uint64 public generationCounter;
    /// @dev The generation, time and release of the last fold by `setCurrentRelease` or `syncRelease`.
    /// While rotation is off, only `setCurrentRelease` folds, and `currentRelease` is the folded
    /// release, or zero once a turn of the schedule has ended after the fold (`_folded`).
    uint64 private foldedGeneration;
    uint64 private foldedAt;
    bytes32 private foldedRelease;
    /// @notice The operator registry this vault follows while rotation is on, set once by
    /// governance; the zero address behaves as rotation off.
    OperatorRegistry public registry;
    TimelockController public immutable governance;
    /// @notice The deployment's multisig, which may pause withdrawals and retire the signer without
    /// the timelock's delay, and nothing else.
    /// @dev Neither the guardian's pause nor its retirement touches deposits or `bookSurplus`.
    address public immutable guardian;
    bool public depositsPaused;
    /// @notice Unix seconds from which withdrawals are no longer paused: `type(uint256).max` while
    /// the timelock pauses them, a guardian pause's end, or zero.
    uint256 public withdrawalsPausedUntil;
    /// @notice Guardian pauses so far.
    uint256 public guardianPauses;
    /// @notice Whether an account's approval nonce is used: paid, or registered in the exit. It
    /// survives every signer change, so an account and nonce pay once across checkpoints, reissues
    /// and signer epochs.
    mapping(address account => mapping(uint64 nonce => bool paid)) public usedNonces;

    /// @notice Seconds from the posting of the latest checkpoint whose challenge window has passed after which anyone
    /// may start the exit (`CheckpointStore.exitCheckpoint`).
    uint64 public immutable exitPeriod;
    /// @notice Seconds from the exit's start during which claims register.
    uint64 public immutable claimWindow;
    /// @notice Seconds without a posted checkpoint after which deposits are refused.
    uint64 public immutable staleAfter;
    /// @notice The checker of the leaves the exit pays against, which also records, for this vault
    /// alone, each registered account's equity and the credits counted into it; created by the vault in its
    /// constructor, at its CREATE nonce 1, from the exit verifier's blueprint.
    ExitVerifier public immutable exitVerifier;
    /// @notice The record of every checkpoint this vault accepts, which alone takes them; deployed with
    /// the vault, at its CREATE nonce 2.
    CheckpointStore public immutable checkpointStore;
    /// @notice The count, running hash and emission times of the vault's deposits, which the constructor creates at
    /// the vault's CREATE nonce 3.
    DepositInputs public immutable depositInputs;
    /// @notice Each deposit's payer and amount, by id, for the exit's refunds.
    mapping(uint256 id => DepositRecord record) public depositRecords;
    /// @notice Each trader deposit's beneficiary, by id, the zero address for the house's, which the
    /// exit matches a receipt the root holds against.
    mapping(uint256 id => address account) public depositAccounts;
    /// @notice USDC base units every payer-funded deposit brought in so far, booked surpluses aside.
    uint256 public totalRefundable;
    /// @notice `totalRefundable` just after deposit `id`.
    mapping(uint256 id => uint256 total) public refundableThrough;

    /// @notice When the exit started, or zero while it has not.
    uint64 public exitStartedAt;
    /// @notice One past the highest deposit id the exit root holds; every deposit from it on is
    /// refunded, but for those `exitRefundableGap` marks.
    uint64 public exitDepositCursor;
    /// @notice The seq and root of the checkpoint the exit froze, which every registration and refund proves
    /// against; both zero while no checkpoint was settled when the exit started.
    uint64 public exitSeq;
    bytes32 public exitRoot;
    /// @notice The deposit ids below the cursor the exit root does not hold, which it refunds.
    mapping(uint256 id => bool refundable) public exitRefundableGap;
    /// @notice USDC base units the exit still owes as refunds of deposits the root does not hold, or
    /// holds pending.
    uint256 public exitRefundReserve;
    /// @notice USDC base units of held principal the exit never pays.
    uint256 public exitHeldReserve;
    /// @dev The canonical principal from the finalised frontier to the cursor, booked surpluses
    /// included, less what the exit terms attribute, which may be negative, and the terms' `unheld`:
    /// the reserve holds the greater of `unheld` and the positive part for the deposits no term
    /// names, and an unmatched receipt's refund moves the first as its id comes to be named.
    int256 private exitUnattributed;
    uint256 private exitUnheld;
    /// @notice Each account's registered claim on its equity, approvals and queued requests.
    mapping(address account => uint256 claim) public exitClaims;
    uint256 public totalExitClaims;
    /// @notice Each account's registered claim on its unpaid distribution, ranked behind `exitClaims`.
    mapping(address account => uint256 claim) public exitDistributionClaims;
    uint256 public totalExitDistributionClaims;
    mapping(address account => bool registered) public exitDistributionRegistered;
    mapping(uint64 requestedSeq => bool registered) public exitQueuedRegistered;
    mapping(uint256 id => bool refunded) public depositRefunded;
    /// @notice Whether the pools below are fixed, which the first payout after the claim window does.
    bool public exitSettled;
    /// @notice USDC base units shared by `exitClaims`, in proportion to each claim.
    uint256 public exitClientPool;
    /// @notice USDC base units shared by `exitDistributionClaims`, in proportion to each claim.
    uint256 public exitDistributionPool;
    /// @notice USDC base units left once claims, refunds and held principal are set aside, which the
    /// timelock may release.
    uint256 public houseRemainder;

    /// @notice The approval's full identity, for the node's reconciliation.
    event WithdrawalPaid(address indexed account, uint256 amount, uint64 indexed nonce, uint64 approvedSeq);
    event SignerChanged(address indexed previousSigner, address indexed signer, bytes32 signerPq, uint64 signerEpoch);
    /// @notice The timelock pointed the vault at another ML-DSA-65 verifier.
    event PqVerifierChanged(address indexed previous, address indexed pqVerifier);
    event PausesChanged(bool depositsPaused, bool withdrawalsPaused);
    /// @notice The guardian paused withdrawals until `until`, its `pauses`-th pause.
    event GuardianPausedWithdrawals(uint256 until, uint256 pauses);
    /// @notice The guardian retired `signer`, the signer of epoch `signerEpoch`.
    event SignerRetired(address indexed signer, uint64 signerEpoch);
    event CurrentReleaseChanged(bytes32 indexed release, uint64 generation, bytes launchDigest, bytes32 configHash);
    /// @notice Governance named the operator registry the vault follows while rotation is on.
    event RegistrySet(address indexed registry);
    /// @notice The registry's path changed the effective release, raising the generation.
    event ReleaseSynced(bytes32 indexed release, uint64 generation);

    /// @notice `amount` USDC base units deposited to trader account `account` by `from`, the caller
    /// whose tokens the vault pulled.
    /// @dev `amount` is what the vault received, less than the call named for a token with a fee on
    /// incoming transfers; the same holds for `HouseDeposited`.
    event Deposited(uint256 indexed id, address indexed account, address indexed from, uint256 amount);

    /// @notice `amount` USDC base units added to house capital by `from`.
    event HouseDeposited(uint256 indexed id, address indexed from, uint256 amount);

    /// @notice Existing vault holdings `amount` beyond recorded deposits booked as house capital.
    /// Unlike HouseDeposited, a surplus books no funding address: whoever calls is not a payer.
    event SurplusBooked(uint256 indexed id, uint256 amount);

    /// @notice `amount` USDC base units paid to `account`, bringing its total to `entitled`, the
    /// distribution checkpoint `seq` proves.
    event DistributionClaimed(address indexed account, uint256 amount, uint256 entitled, uint64 seq);

    /// @notice The exit started against checkpoint `seq`'s `root`, owing `refundReserve` in refunds
    /// of deposits from `depositCursor` on or pending in the root, and keeping `heldReserve`.
    event ExitStarted(
        uint64 indexed seq, bytes32 root, uint64 depositCursor, uint256 refundReserve, uint256 heldReserve
    );
    /// @notice `amount` USDC base units added to `account`'s exit claim.
    event ExitClaimRegistered(address indexed account, uint256 amount);
    /// @notice `amount` USDC base units of unpaid distribution registered for `account`.
    event ExitDistributionRegistered(address indexed account, uint256 amount);
    /// @notice The pools fixed once the claim window closed.
    event ExitSettled(uint256 clientPool, uint256 distributionPool, uint256 houseRemainder);
    event ExitPaid(address indexed account, uint256 amount);
    event DepositRefunded(uint256 indexed id, address indexed payer, uint256 amount);
    event HouseRemainderReleased(address indexed to, uint256 amount);

    error ZeroAddress();
    error InvalidAmount(uint256 amount);
    error InvalidPqSignature();
    error NoPqKey();
    error UnsupportedChain();
    error InvalidGovernance();
    /// @notice The exit verifier blueprint the constructor was given holds other code than `EXIT_VERIFIER_BLUEPRINT_CODEHASH`
    /// names.
    error WrongExitVerifierBlueprint();
    error UnauthorizedGovernance();
    error UnauthorizedGuardian();
    error NoSigner();
    error DepositsPaused();
    error WithdrawalsPaused();
    error InvalidWithdrawal();
    error InvalidWithdrawalTime();
    error InvalidSignerEpoch();
    error WithdrawalAlreadyPaid();
    error UnknownCheckpoint();
    error InvalidApprovalProof();
    error InvalidWithdrawalSigner();
    error InexactWithdrawalTransfer();
    error NoSurplus(uint256 surplus);
    error NoCheckpoint();
    error InvalidEntitlementProof();
    error NothingToClaim(uint256 entitled, uint256 claimed);
    error InvalidLaunchDigest();
    error InvalidExitSchedule();
    error CheckpointsStale();
    error ExitActive();
    error ExitNotDue(uint256 dueAt);
    error ExitNotStarted();
    error ClaimWindowClosed();
    error ClaimWindowOpen(uint256 closesAt);
    error InvalidExitProof();
    error AlreadyRegistered();
    error NoExitClaim();
    error NoHouseRemainder();
    error NotRefundable(uint256 id);
    error RegistryAlreadySet(address registry);
    error RotationActive();
    error NotTheRegisteredEnclave(address signer, address enclave);
    error UnauthorizedSchedule();
    /// @notice Raised by the checkpoint store through `withdraw`, `claimDistribution` and `claimRoot`: nothing
    /// proven against checkpoint `seq` pays before `payableFrom`.
    error ChallengeWindowOpen(uint64 seq, uint256 payableFrom);
    /// @notice Raised by the checkpoint store through `withdraw` and `claimDistribution`: the cap on payments
    /// against young checkpoints is reached, and one against checkpoint `seq` pays from `uncappedFrom`.
    error YoungCheckpointCapReached(uint64 seq, uint256 uncappedFrom);
    /// @notice Raised by the checkpoint store through `withdraw` and `claimDistribution`: a strike of signer epoch
    /// `through` pauses payments until a checkpoint of a later epoch is settled.
    error StrikePaused(uint64 through);
    /// @notice Raised by the checkpoint store through `withdraw`, `claimDistribution` and `claimRoot`: a challenge
    /// holds checkpoint `held`, at or before checkpoint `seq`.
    error CheckpointHeld(uint64 seq, uint64 held);

    /// @param checkpointSigner_ The first epoch's enclave address.
    /// @param checkpointSignerPq_ The first epoch's PQ key id, whose blob the key store must hold before the
    /// first checkpoint.
    /// @param pqVerifier_ The ML-DSA-65 verifier.
    /// @param exitVerifierBlueprint_ A contract whose code is the exit verifier's blueprint
    /// (`EXIT_VERIFIER_BLUEPRINT_CODEHASH`), which the vault creates its exit verifier from. The vault's initcode holds
    /// its checkpoint store's, so with the exit verifier's as well it would pass EIP-3860's limit once the constructor
    /// arguments are appended.
    /// @param governance_ The deployment's timelock. It installs the signer (`setSigner`), which while
    /// rotation is on can only be the enclave the operator in effect registered; sets the release that
    /// holds the signer's key while rotation is off; and alone unpauses. The registry's schedule also
    /// installs a signer, with no timelock, when it promotes a member's standby key pair (`promoteSigner`). The
    /// constructor reverts with `InvalidGovernance` when `governance_` has no code. It also reverts with
    /// `InvalidGovernance` when the timelock's minimum delay is zero.
    /// @param guardian_ The deployment's multisig, which may also pause withdrawals and retire the
    /// signer at once.
    /// @param exitTimes_ The exit's timings (`ExitTimes`), together so that the constructor's arguments, with the
    /// exit verifier among them, decode within the legacy pipeline's stack.
    /// @param checkpointTerms_ The store's terms (`CheckpointStore.Terms`): the stamp tolerance, the challenge
    /// window, which the exit period must exceed, the cap's share and how long a checkpoint is young.
    /// @param disputeContracts_ The dispute contracts named at deployment, which the store keeps
    /// (`isDisputeContract`).
    constructor(
        IERC20 usdc_,
        address checkpointSigner_,
        bytes32 checkpointSignerPq_,
        PqVerifier pqVerifier_,
        address exitVerifierBlueprint_,
        TimelockController governance_,
        address guardian_,
        ExitTimes memory exitTimes_,
        CheckpointStore.Terms memory checkpointTerms_,
        address[] memory disputeContracts_
    ) {
        if (address(usdc_) == address(0) || checkpointSigner_ == address(0) || guardian_ == address(0)) {
            revert ZeroAddress();
        }
        if (checkpointSignerPq_ == 0) revert NoPqKey();
        if (address(pqVerifier_).code.length == 0) revert ZeroAddress();
        if (block.chainid > type(uint64).max) revert UnsupportedChain();
        if (address(governance_).code.length == 0 || governance_.getMinDelay() == 0) revert InvalidGovernance();
        _requireExitSchedule(exitTimes_, governance_.getMinDelay(), checkpointTerms_.challengeWindow);
        usdc = usdc_;
        (domainSeparator, deployedChainId) = (_buildDomainSeparator(), block.chainid);
        checkpointSigner = checkpointSigner_;
        signerAtEpoch[signerEpoch] = checkpointSigner_;
        signerPqAtEpoch[signerEpoch] = checkpointSignerPq_;
        pqVerifier = pqVerifier_;
        signerSince = uint64(block.timestamp);
        wasSigner[checkpointSigner_] = true;
        governance = governance_;
        guardian = guardian_;
        (exitPeriod, claimWindow, staleAfter) = (exitTimes_.exitPeriod, exitTimes_.claimWindow, exitTimes_.staleAfter);
        exitVerifier = _createExitVerifier(exitVerifierBlueprint_);
        // Second, at CREATE nonce 2, where the node finds it.
        checkpointStore = new CheckpointStore(usdc_, checkpointTerms_, disputeContracts_);
        // Third, at CREATE nonce 3.
        depositInputs = new DepositInputs();
    }

    /// @dev Reverts `InvalidExitSchedule` unless the exit period is longer than the timelock's delay `delay` and the
    /// challenge window `window`, the claim window and the staleness are nonzero, and the staleness is at most the
    /// exit period.
    function _requireExitSchedule(ExitTimes memory times, uint256 delay, uint64 window) private pure {
        if (
            times.exitPeriod <= delay || times.exitPeriod <= window || times.claimWindow == 0 || times.staleAfter == 0
                || times.staleAfter > times.exitPeriod
        ) revert InvalidExitSchedule();
    }

    /// @dev Creates the vault's exit verifier, at its CREATE nonce 1, from `blueprint`'s code past its first byte: the
    /// creation code `EXIT_VERIFIER_BLUEPRINT_CODEHASH` fixes, run by the vault, so the verifier starts empty and names
    /// the vault as its deployer. Reverts `WrongExitVerifierBlueprint` for any other code.
    function _createExitVerifier(address blueprint) private returns (ExitVerifier verifier) {
        if (blueprint.codehash != EXIT_VERIFIER_BLUEPRINT_CODEHASH) revert WrongExitVerifierBlueprint();
        assembly ("memory-safe") {
            let size := sub(extcodesize(blueprint), 1)
            let code := mload(0x40)
            extcodecopy(blueprint, code, 1, size)
            verifier := create(0, code, size)
            if iszero(verifier) {
                returndatacopy(code, 0, returndatasize())
                revert(code, returndatasize())
            }
        }
    }

    modifier onlyGovernance() {
        if (msg.sender != address(governance)) revert UnauthorizedGovernance();
        _;
    }

    modifier onlyGuardian() {
        if (msg.sender != guardian) revert UnauthorizedGuardian();
        _;
    }

    /// @notice Installs the pair `signer` and `signerPq`, the PQ key id whose blob the key store holds, in a
    /// new signer epoch. Retires existing withdrawal authorizations, including when reusing the signer address.
    /// While the registry has rotation on, only the enclave address the operator in effect
    /// registered installs, so a promotion or election's standby is the only new signer.
    function setSigner(address signer, bytes32 signerPq) external onlyGovernance {
        if (signer == address(0)) revert ZeroAddress();
        if (signerPq == 0) revert NoPqKey();
        (bool rotation,,,) = _rotation();
        if (rotation) {
            address enclave = registry.operatorEnclave();
            if (signer != enclave) revert NotTheRegisteredEnclave(signer, enclave);
        }
        _install(signer, signerPq);
    }

    /// @notice Installs the pair `signer` and `signerPq`, the standby key pair of the member the registry's
    /// schedule promotes, in a new signer epoch, as `setSigner` does but with no timelock: only the schedule
    /// calls it, and only for a vouched standby key pair, whose blob the schedule stored at its registration.
    /// Refused once the exit has started and while the guardian has retired the signer, but not once a strike has
    /// retired it (`CheckpointStore.epochStruck`).
    /// @dev No registered-enclave check applies, as `setSigner`'s does while rotation is on.
    function promoteSigner(address signer, bytes32 signerPq) external {
        if (msg.sender != address(registry.schedule())) revert UnauthorizedSchedule();
        if (exitStartedAt != 0) revert ExitActive();
        if (checkpointSigner == address(0) && struckEpoch != signerEpoch) revert NoSigner();
        if (signer == address(0)) revert ZeroAddress();
        if (signerPq == 0) revert NoPqKey();
        _install(signer, signerPq);
    }

    /// @dev Makes `signer` and `signerPq` the signer pair of the next epoch.
    function _install(address signer, bytes32 signerPq) private {
        address previous = checkpointSigner;
        checkpointSigner = signer;
        signerEpoch++;
        signerAtEpoch[signerEpoch] = signer;
        signerPqAtEpoch[signerEpoch] = signerPq;
        signerSince = uint64(block.timestamp);
        wasSigner[signer] = true;
        emit SignerChanged(previous, signer, signerPq, signerEpoch);
    }

    /// @notice The PQ key id of the signer epoch in force.
    function checkpointSignerPq() external view returns (bytes32) {
        return signerPqAtEpoch[signerEpoch];
    }

    /// @notice Points the vault at another ML-DSA-65 verifier, as after a flaw in the one in use. Only the timelock
    /// may call `setPqVerifier`. The call reverts with `ZeroAddress` when `pqVerifier_` has no code.
    /// @dev The checkpoint store reads `pqVerifier` from this vault at each check. So do the `LogHeads`, `FaultProof`
    /// and `ReplayDispute` contracts that serve this vault. While the registry follows this vault, the registry's
    /// `RegistrationCheck` and the `StandbyCheck` of the registry's schedule read `pqVerifier` too. One call to
    /// `setPqVerifier` therefore changes the verifier that the vault, the checkpoint store and each of the contracts
    /// named above use.
    function setPqVerifier(PqVerifier pqVerifier_) external onlyGovernance {
        if (address(pqVerifier_).code.length == 0) revert ZeroAddress();
        emit PqVerifierChanged(address(pqVerifier), address(pqVerifier_));
        pqVerifier = pqVerifier_;
    }

    /// @notice Names the operator registry the vault follows while rotation is on. Set once, after
    /// both contracts deploy.
    function setRegistry(address registry_) external onlyGovernance {
        if (registry_.code.length == 0) revert ZeroAddress();
        if (address(registry) != address(0)) revert RegistryAlreadySet(address(registry));
        registry = OperatorRegistry(registry_);
        emit RegistrySet(registry_);
    }

    /// @notice The release that holds the enclave's keys: `keccak256` of its 48-byte SEV-SNP launch
    /// measurement and the SHA-256 of the config file it runs with. A node opens its sealed keys only
    /// while it is this release, and hands them only to this release, so no code or config receives
    /// the key without the timelock delay. While the registry has rotation on (`rotationEnabled`: its
    /// switch, or a drawn turn naming the operator), it is the registry's named operator's release.
    /// While rotation is off, it is the release last folded, which only `setCurrentRelease` changes
    /// then: the one the keys were on when rotation turned off, or none (zero) once an installation
    /// has ended the drawn turns, until `setCurrentRelease` names one.
    function currentRelease() public view returns (bytes32 release) {
        bool rotation;
        uint64 until;
        (rotation, release,, until) = _rotation();
        if (!rotation) release = _folded(until);
    }

    /// @notice The generation of `currentRelease()`: a node seals its keys under the generation it
    /// runs in and opens only a copy sealed under the current one, so a release named again takes
    /// the keys afresh from the running release instead of reopening an old copy. While a turn of
    /// the registry's schedule names the operator, the turn's; otherwise the last fold's.
    function releaseGeneration() external view returns (uint64) {
        (,, uint64 turn,) = _rotation();
        return turn != 0 ? turn : foldedGeneration;
    }

    /// @notice The release the generation was folded at: `currentRelease()` while a turn names the
    /// operator; otherwise the release `setCurrentRelease` or `syncRelease` last folded, or zero once
    /// a turn has named the operator since that fold. A node reads this beside `currentRelease()`
    /// and refuses to seal or hand over keys until the two agree, so a key service never seals under
    /// a generation a later sync would supersede.
    function syncedRelease() external view returns (bytes32) {
        (, bytes32 release, uint64 turn, uint64 until) = _rotation();
        return turn != 0 ? release : _folded(until);
    }

    /// @notice Folds a registry-driven release change into this contract's state, raising the
    /// release generation: anyone calls it once an election or promotion moves the operator, or the
    /// operator in effect moves its own release through the registry's `setRelease`, while rotation
    /// is on. A node seals its keys only after this, so they are sealed under the generation the
    /// release change raised. A no-op while a turn names the operator, whose generation the schedule
    /// holds, and while rotation is off, when only `setCurrentRelease` names a release.
    function syncRelease() public {
        (bool rotation, bytes32 release, uint64 turn, uint64 until) = _rotation();
        if (turn != 0 || !rotation) return;
        if (release == foldedRelease && until <= foldedAt) return;
        emit ReleaseSynced(release, _fold(release));
    }

    /// @notice Hands the registry's schedule the next generation, for a turn whose member was not
    /// named under one already.
    function reserveGeneration() external returns (uint64) {
        if (msg.sender != address(registry.schedule())) revert UnauthorizedSchedule();
        return ++generationCounter;
    }

    /// @notice Makes the release with SEV-SNP launch measurement `launchDigest`, running the config
    /// whose SHA-256 is `configHash`, the one that holds the enclave's keys, in a new generation: the
    /// running release hands them to it, and no copy sealed in an earlier generation opens. Applies
    /// only while rotation is off; while it is on, the registry's operator names the release, and
    /// the operator in effect upgrades by moving to a release the timelock approved for it.
    /// @dev Raises the generation even for the release already current. Changes no signer or epoch, so
    /// outstanding withdrawal authorizations stay valid across an upgrade or a config change.
    function setCurrentRelease(bytes calldata launchDigest, bytes32 configHash) external onlyGovernance {
        if (launchDigest.length != 48) revert InvalidLaunchDigest();
        (bool rotation,,,) = _rotation();
        if (rotation) revert RotationActive();
        bytes32 release = keccak256(abi.encodePacked(launchDigest, configHash));
        emit CurrentReleaseChanged(release, _fold(release), launchDigest, configHash);
    }

    /// @dev The registry's `rotationState`: rotation off without a registry.
    function _rotation() private view returns (bool, bytes32, uint64, uint64) {
        OperatorRegistry reg = registry;
        if (address(reg) == address(0)) return (false, 0, 0, 0);
        return reg.rotationState();
    }

    /// @dev The release the last fold made current, or zero when the turn of the schedule that started
    /// last ends after that fold (`until`): the turn's generation superseded it.
    function _folded(uint64 until) private view returns (bytes32) {
        return until > foldedAt ? bytes32(0) : foldedRelease;
    }

    /// @dev Makes `release` the folded release in the next generation.
    function _fold(bytes32 release) private returns (uint64 generation) {
        generation = ++generationCounter;
        (foldedGeneration, foldedAt, foldedRelease) = (generation, uint64(block.timestamp), release);
    }

    /// @notice Independently pauses deposits (including house capital) and withdrawal claims. A
    /// withdrawal pause holds until the timelock lifts it, which also ends a guardian pause.
    /// @dev The deposit pause covers `bookSurplus` too. A paused withdrawal uses no nonce, and
    /// checkpoints post under either pause.
    function setPauses(bool depositsPaused_, bool withdrawalsPaused_) external onlyGovernance {
        depositsPaused = depositsPaused_;
        withdrawalsPausedUntil = withdrawalsPaused_ ? type(uint256).max : 0;
        emit PausesChanged(depositsPaused_, withdrawalsPaused_);
    }

    /// @notice Pauses withdrawal and distribution claims for `GUARDIAN_PAUSE` from now. A pause in
    /// force cannot be extended this way; only the timelock holds one longer.
    function pauseWithdrawals() external onlyGuardian {
        if (withdrawalsPaused()) revert WithdrawalsPaused();
        uint256 until = block.timestamp + GUARDIAN_PAUSE;
        withdrawalsPausedUntil = until;
        emit GuardianPausedWithdrawals(until, ++guardianPauses);
    }

    /// @notice Clears the signer, so no withdrawal signed in the current epoch, checkpoint, or claim on
    /// a root of this epoch is accepted again; installing a signer through the timelock starts the
    /// next epoch. The guardian calls it, and so does the checkpoint store for a strike of the signer's key
    /// (`CheckpointStore.strike`), which marks the epoch as `struckEpoch`, so the schedule's promotion may install
    /// a signer too, as it may not after the guardian's.
    /// @dev The retirement never expires. It leaves `signerEpoch` and `signerAtEpoch` as they were.
    /// The guardian's reverts `NoSigner` once retired; the store's then returns marking nothing, so a strike after the
    /// guardian's retirement leaves the promotion closed.
    function retireSigner() external {
        address retired = checkpointSigner;
        if (msg.sender == address(checkpointStore)) {
            if (retired == address(0)) return;
            struckEpoch = signerEpoch;
        } else {
            if (msg.sender != guardian) revert UnauthorizedGuardian();
            if (retired == address(0)) revert NoSigner();
        }
        checkpointSigner = address(0);
        emit SignerRetired(retired, signerEpoch);
    }

    /// @notice Whether withdrawal and distribution claims are paused, by the timelock or the guardian.
    function withdrawalsPaused() public view returns (bool) {
        return block.timestamp < withdrawalsPausedUntil;
    }

    /// @notice Whether `account` is one of the vault's dispute contracts (`CheckpointStore.isDisputeContract`), which
    /// `Staking` asks before a slash and the bond escrow before a bond.
    function isDisputeContract(address account) external view returns (bool) {
        return checkpointStore.isDisputeContract(account);
    }

    /// @notice Whether a checkpoint has been posted (`CheckpointStore.hasCheckpoint`).
    function hasCheckpoint() public view returns (bool) {
        return checkpointStore.hasCheckpoint();
    }

    /// @notice The latest checkpoint's seq, zero before the first (`CheckpointStore.latestSeq`).
    function latestSeq() public view returns (uint64) {
        return checkpointStore.latestSeq();
    }

    /// @notice The latest checkpoint's root, zero before the first (`CheckpointStore.latestRoot`).
    function latestRoot() public view returns (bytes32) {
        return checkpointStore.latestRoot();
    }

    /// @notice When the latest checkpoint was posted, or, before the first, when the vault was deployed
    /// (`CheckpointStore.lastCheckpointAt`).
    function lastCheckpointAt() public view returns (uint64) {
        return checkpointStore.lastCheckpointAt();
    }

    /// @notice Pays a signed approval included in an accepted checkpoint, once per account and nonce.
    /// @dev Anyone may relay it; the USDC, in whole base units as approved, always goes to
    /// `withdrawal.account`, which may be neither zero nor this vault, and a zero amount is refused.
    /// The signature must recover the current signer and `signerEpoch` be the current epoch, so a
    /// rotation ends every earlier epoch's authorizations at once; a reissue keeps the account,
    /// amount, nonce and `approvedSeq` its leaf binds. `expiresAt` is exactly `WITHDRAWAL_LIFETIME`
    /// after `issuedAt`, which may not be in the future, and must be after the block's time.
    /// `checkpointSeq` must be accepted, at least `approvedSeq` and settled, and while it is
    /// young the payment counts against the cap (`CheckpointStore.spend`), both checked last, so a refusal no wait
    /// ends, its proof's or its signature's, is named before them. The nonce is spent before the transfer, and an
    /// inexact transfer reverts both. `signature` and `pqSignature` are the signer's over `withdrawalDigest`, as
    /// `CheckpointStore.postCheckpoint` takes them.
    function withdraw(
        Withdrawal calldata withdrawal,
        uint64 checkpointSeq,
        bytes32[] calldata siblings,
        bytes calldata signature,
        bytes calldata pqSignature
    ) external nonReentrant {
        if (exitStartedAt != 0) revert ExitActive();
        if (withdrawalsPaused()) revert WithdrawalsPaused();
        if (withdrawal.account == address(0) || withdrawal.account == address(this) || withdrawal.amount == 0) {
            revert InvalidWithdrawal();
        }
        if (usedNonces[withdrawal.account][withdrawal.nonce]) revert WithdrawalAlreadyPaid();
        if (withdrawal.signerEpoch != signerEpoch) revert InvalidSignerEpoch();
        if (
            uint256(withdrawal.expiresAt) != uint256(withdrawal.issuedAt) + WITHDRAWAL_LIFETIME
                || withdrawal.issuedAt > block.timestamp || withdrawal.expiresAt <= block.timestamp
        ) revert InvalidWithdrawalTime();
        if (checkpointSeq < withdrawal.approvedSeq) revert UnknownCheckpoint();
        bytes32 root = _paymentRoot(checkpointSeq, false);
        if (!_verifyApproval(withdrawal, root, siblings)) revert InvalidApprovalProof();
        bytes32 digest = withdrawalDigest(withdrawal);
        if (ECDSA.recover(digest, signature) != checkpointSigner) revert InvalidWithdrawalSigner();
        _requirePq(digest, pqSignature);
        _spend(checkpointSeq, withdrawal.amount);
        usedNonces[withdrawal.account][withdrawal.nonce] = true;
        totalWithdrawn += withdrawal.amount;
        _pay(withdrawal.account, withdrawal.amount);
        emit WithdrawalPaid(withdrawal.account, withdrawal.amount, withdrawal.nonce, withdrawal.approvedSeq);
    }

    /// @notice The EIP-712 digest signed by the currently attested enclave.
    function withdrawalDigest(Withdrawal calldata withdrawal) public view returns (bytes32) {
        return MessageHashUtils.toTypedDataHash(
            _domainSeparator(),
            keccak256(
                abi.encode(
                    WITHDRAWAL_TYPEHASH,
                    withdrawal.account,
                    withdrawal.amount,
                    withdrawal.nonce,
                    withdrawal.approvedSeq,
                    withdrawal.signerEpoch,
                    withdrawal.issuedAt,
                    withdrawal.expiresAt
                )
            )
        );
    }

    /// @dev The EIP-712 domain of `withdrawalDigest`, `EngineWithdrawal` version `1` on this chain at this vault, as
    /// OpenZeppelin's `EIP712` builds it: cached for the chain the vault was deployed on, built afresh on another.
    /// To stay within EIP-170's size limit, the vault builds the domain in its own code rather than inheriting
    /// OpenZeppelin's `EIP712`. The vault therefore has no ERC-5267 `eip712Domain()` view.
    function _domainSeparator() private view returns (bytes32) {
        return block.chainid == deployedChainId ? domainSeparator : _buildDomainSeparator();
    }

    function _buildDomainSeparator() private view returns (bytes32) {
        return keccak256(abi.encode(DOMAIN_TYPEHASH, DOMAIN_NAME, DOMAIN_VERSION, block.chainid, address(this)));
    }

    /// @dev Reverts unless `pqSignature` is the key's of the epoch in force over `digest`.
    /// A call that fails, returns other than one word, or returns another word, an address with no code
    /// included, is a refusal. The call takes all the gas left, so the only cap is the replaceable
    /// `PqVerifier`'s; a call starved by a relayer's low gas limit is a refusal too.
    function _requirePq(bytes32 digest, bytes calldata pqSignature) private view {
        bytes32 keyId = signerPqAtEpoch[signerEpoch];
        PqVerifier verifier = pqVerifier;
        bytes4 magic = PqVerifier.verify.selector;
        bool valid;
        // abi.encodeCall(PqVerifier.verify, (keyId, digest, pqSignature)), with the reply read into scratch space.
        assembly ("memory-safe") {
            let data := mload(0x40)
            let length := pqSignature.length
            let padded := and(add(length, 31), not(31))
            mstore(add(add(data, 132), length), 0)
            mstore(data, magic)
            mstore(add(data, 4), keyId)
            mstore(add(data, 36), digest)
            mstore(add(data, 68), 0x60)
            mstore(add(data, 100), length)
            calldatacopy(add(data, 132), pqSignature.offset, length)
            let ok := staticcall(gas(), verifier, data, add(132, padded), 0, 32)
            valid := and(and(ok, eq(returndatasize(), 32)), eq(mload(0), magic))
        }
        if (!valid) revert InvalidPqSignature();
    }

    /// @dev Whether `siblings` prove `withdrawal`'s approval leaf, keyed by account and nonce, against
    /// `root`.
    function _verifyApproval(Withdrawal calldata withdrawal, bytes32 root, bytes32[] calldata siblings)
        private
        view
        returns (bool)
    {
        bytes32 key = keccak256(abi.encodePacked(APPROVAL_LEAF, withdrawal.account, withdrawal.nonce));
        bytes32 valueHash =
            keccak256(abi.encode(withdrawal.account, withdrawal.amount, withdrawal.nonce, withdrawal.approvedSeq));
        return _proves(root, key, valueHash, siblings);
    }

    function _pay(address account, uint256 amount) private {
        if (withdrawalsPaused()) revert WithdrawalsPaused();
        _transferExact(account, amount);
    }

    /// @dev The root a withdrawal, or a distribution claim when `claim`, proves against at checkpoint `seq`,
    /// whatever its window (`CheckpointStore.paymentRoot`).
    function _paymentRoot(uint64 seq, bool claim) private view returns (bytes32) {
        return checkpointStore.paymentRoot(seq, claim);
    }

    /// @dev Admits a payment of `amount` against checkpoint `seq` once its other checks have passed
    /// (`CheckpointStore.spend`).
    function _spend(uint64 seq, uint256 amount) private {
        checkpointStore.spend(seq, amount);
    }

    /// @dev Transfers exactly `amount` to `account`, reverting on any other debit or credit.
    function _transferExact(address account, uint256 amount) private {
        uint256 vaultBefore = usdc.balanceOf(address(this));
        uint256 accountBefore = usdc.balanceOf(account);
        usdc.safeTransfer(account, amount);
        uint256 vaultAfter = usdc.balanceOf(address(this));
        uint256 accountAfter = usdc.balanceOf(account);
        if (
            vaultAfter > vaultBefore || vaultBefore - vaultAfter != amount || accountAfter < accountBefore
                || accountAfter - accountBefore != amount
        ) revert InexactWithdrawalTransfer();
    }

    /// @notice Pays `account` the USDC its cumulative distribution `entitled` adds to what it was
    /// already paid, once `siblings` prove that distribution against the root of checkpoint
    /// `checkpointSeq` (see `claimRoot`), counting against the cap while that checkpoint is young
    /// (`CheckpointStore.spend`). Anyone may relay a claim; the USDC always goes to `account`. It names, in this
    /// order, `ExitActive`, `UnknownCheckpoint`, `InvalidSignerEpoch`, `NoSigner`, `InvalidEntitlementProof`,
    /// `NothingToClaim`, `WithdrawalsPaused`, `ChallengeWindowOpen`, `CheckpointHeld`, `StrikePaused` and
    /// `YoungCheckpointCapReached`: every refusal that the checkpoint's ageing and its challenges' resolution do not
    /// end before those that they do.
    /// @return amount The USDC base units paid.
    function claimDistribution(address account, uint256 entitled, uint64 checkpointSeq, bytes32[] calldata siblings)
        external
        nonReentrant
        returns (uint256 amount)
    {
        if (exitStartedAt != 0) revert ExitActive();
        bytes32 root = _paymentRoot(checkpointSeq, true);
        bytes32 key = keccak256(abi.encodePacked(DISTRIBUTION_LEAF, account));
        if (!_proves(root, key, keccak256(abi.encode(entitled)), siblings)) revert InvalidEntitlementProof();
        uint256 claimed = distributionsClaimed[account];
        if (entitled <= claimed) revert NothingToClaim(entitled, claimed);
        if (withdrawalsPaused()) revert WithdrawalsPaused();
        amount = entitled - claimed;
        _spend(checkpointSeq, amount);
        distributionsClaimed[account] = entitled;
        distributionsPaid += amount;
        emit DistributionClaimed(account, amount, entitled, checkpointSeq);
        _pay(account, amount);
    }

    /// @notice The root a claim proves against, a distribution's here and an emission's at `MonkeyMinter`:
    /// checkpoint `seq`'s, once the vault has recorded it and it is settled, in the signer epoch still in force. A
    /// rotation or a guardian's retirement ends the claims on every earlier root, and the next signer's first
    /// checkpoint proves at least as much. Reverts, in this order, `UnknownCheckpoint`, `InvalidSignerEpoch`,
    /// `NoSigner`, `ChallengeWindowOpen` or `CheckpointHeld`.
    function claimRoot(uint64 seq) public view returns (bytes32) {
        return checkpointStore.claimRoot(seq);
    }

    /// @notice Whether no checkpoint has been posted for `staleAfter`, so deposits are refused.
    function checkpointsStale() public view returns (bool) {
        return block.timestamp >= uint256(lastCheckpointAt()) + staleAfter;
    }

    /// @notice Starts the exit against the latest settled checkpoint, once the latest checkpoint whose challenge
    /// window has passed, held or not, was posted `exitPeriod` ago (`CheckpointStore.exitCheckpoint`), and freezes it
    /// as the exit's; anyone may call it, and it is permanent. `terms` and `siblings` prove the root's exit terms leaf;
    /// with no checkpoint settled, they are ignored, and every deposit is refunded; with none past its window, the
    /// period counts from the vault's deployment. The ids below the cursor the root does not hold are as few as a
    /// reorganisation the engine was still applying leaves, at most 64.
    function startExit(ExitVerifier.ExitTerms calldata terms, bytes32[] calldata siblings) external {
        if (exitStartedAt != 0) revert ExitActive();
        (bool posted, uint64 seq, bytes32 root) = checkpointStore.exitCheckpoint(exitPeriod);
        (exitSeq, exitRoot) = (seq, root);
        uint64 cursor;
        uint256 pending;
        uint256 held;
        uint256 unheld;
        if (posted) {
            if (!exitVerifier.provesTerms(root, terms, siblings)) revert InvalidExitProof();
            // A root never holds more deposits than the vault received; were it to, refund none past it.
            cursor = terms.depositCursor < depositCount ? terms.depositCursor : uint64(depositCount);
            pending = _usdcCeil(terms.pending);
            held = _usdcCeil(terms.held);
            // The named gaps reserve the payer-funded principal of the vault's own records at their
            // ids, and `unheld` the principal of the unnamed ids below the cursor, at the last
            // amounts the engine saw: whatever no gap names stays in the vault rather than reaching
            // the pools.
            unheld = _usdcCeil(terms.unheld);
        }
        if (posted && terms.depositBase > cursor) revert InvalidExitProof();
        uint256 refunds = totalRefundable - (cursor == 0 ? 0 : refundableThrough[cursor - 1]);
        uint256 named;
        // Every deposit below the cursor is one the root holds, a named gap, or an unnamed one:
        // attribute them and reserve the greater of the engine's estimate and the canonical
        // remainder, so no unnamed deposit's principal reaches the pools.
        if (posted) named = _attributeSpan(cursor, terms);
        exitUnheld = unheld;
        exitStartedAt = uint64(block.timestamp);
        exitDepositCursor = cursor;
        exitRefundReserve = refunds + pending + named + _unnamedReserve();
        exitHeldReserve = held;
        emit ExitStarted(exitSeq, root, cursor, exitRefundReserve, held);
    }

    /// @notice Registers `account`'s equity at the exit root's marks, less its unfinalised principal,
    /// as its claim, once (`ExitVerifier.exitRegistered`). Anyone may register for any account; the
    /// claim is always the account's. See `ExitVerifier.accountClaim`.
    function registerExit(
        address account,
        ExitVerifier.AccountState calldata state,
        ExitVerifier.PositionState[] calldata positions,
        ExitVerifier.MarketState[] calldata markets
    ) external {
        _requireClaimWindow();
        _addExitClaim(account, exitVerifier.accountClaim(exitRoot, account, state, positions, markets));
    }

    /// @notice Adds to the registered `account`'s claim the principal of its unfinalised `credits`
    /// whose deposits this vault's records match, each credit once, in any batches. Anyone may submit
    /// them; a credit only ever adds to its own account. See `ExitVerifier.creditClaim`.
    function registerExitCredits(address account, ExitVerifier.ReceiptLeaf[] calldata credits) external {
        _requireClaimWindow();
        _addExitClaim(account, exitVerifier.creditClaim(exitRoot, account, credits));
    }

    /// @notice Registers an approval the exit root holds and the vault has not paid, whose amount the
    /// account's balance no longer holds, as part of its claim. It uses the approval's nonce.
    function registerExitWithdrawal(ExitVerifier.Approval calldata approval, bytes32[] calldata siblings) external {
        _requireClaimWindow();
        if (usedNonces[approval.account][approval.nonce]) revert WithdrawalAlreadyPaid();
        if (!exitVerifier.provesApproval(exitRoot, approval, siblings)) revert InvalidApprovalProof();
        usedNonces[approval.account][approval.nonce] = true;
        _addExitClaim(approval.account, approval.amount);
    }

    /// @notice Registers a queued request's unapproved remainder, which the account's balance no
    /// longer holds, as part of its claim, once per request.
    function registerExitQueued(ExitVerifier.QueuedWithdrawal calldata queued, bytes32[] calldata siblings) external {
        _requireClaimWindow();
        if (exitQueuedRegistered[queued.requestedSeq]) revert AlreadyRegistered();
        if (!exitVerifier.provesQueued(exitRoot, queued, siblings)) revert InvalidExitProof();
        exitQueuedRegistered[queued.requestedSeq] = true;
        // The queue holds whole base units; a fraction would round down.
        _addExitClaim(queued.account, queued.remaining > 0 ? uint256(int256(queued.remaining) / USDC_UNIT) : 0);
    }

    /// @notice Registers the part of `account`'s cumulative distribution at the exit root it was not
    /// already paid, once; distribution claims are paid only from what client claims leave.
    function registerExitDistribution(address account, uint256 entitled, bytes32[] calldata siblings) external {
        _requireClaimWindow();
        if (exitDistributionRegistered[account]) revert AlreadyRegistered();
        if (!exitVerifier.provesDistribution(exitRoot, account, entitled, siblings)) {
            revert InvalidEntitlementProof();
        }
        exitDistributionRegistered[account] = true;
        uint256 claimed = distributionsClaimed[account];
        uint256 owed = entitled > claimed ? entitled - claimed : 0;
        exitDistributionClaims[account] = owed;
        totalExitDistributionClaims += owed;
        emit ExitDistributionRegistered(account, owed);
    }

    /// @notice Pays `account` its share of each pool for the claims registered to it, once the claim
    /// window has closed. Anyone may relay; the USDC always goes to `account`.
    /// @return amount The USDC base units paid.
    function claimExit(address account) external nonReentrant returns (uint256 amount) {
        _settle();
        uint256 claim = exitClaims[account];
        uint256 distribution = exitDistributionClaims[account];
        if (claim == 0 && distribution == 0) revert NoExitClaim();
        exitClaims[account] = 0;
        exitDistributionClaims[account] = 0;
        if (claim != 0) amount = Math.mulDiv(claim, exitClientPool, totalExitClaims);
        if (distribution != 0) {
            amount += Math.mulDiv(distribution, exitDistributionPool, totalExitDistributionClaims);
        }
        emit ExitPaid(account, amount);
        if (amount != 0) _transferExact(account, amount);
    }

    /// @notice Refunds deposit `id` — every id from the exit root's deposit cursor on, and the ids
    /// below it the root does not hold — to the address that paid it, once the exit has started.
    function refundDeposit(uint256 id) external nonReentrant {
        if (exitStartedAt == 0) revert ExitNotStarted();
        if (id < exitDepositCursor && !exitRefundableGap[id]) revert NotRefundable(id);
        _refund(id);
    }

    /// @notice Refunds the deposit at `leaf.depositId` to the address that paid it, from the receipt
    /// the exit root holds at that id, a leaf of kind `kind` (see `ExitVerifier.provesReceipt`). A
    /// pending receipt whose payer, amount and beneficiary the vault's records have is refunded from
    /// the pending reserve, at any time after the start. A held, pending or credited receipt the
    /// records do not match names an id whose deposit no claim pays: one a reorganisation moved, or
    /// one that took an orphaned receipt's id. Like a named gap, it lies from the finalised frontier
    /// on, since the engine holds no live receipt below its frontier that the vault's records do not
    /// match. That deposit is refunded too, ranking ahead of claims as a gap's refund does, so it is
    /// reserved and paid only while claims register; at an id the vault never assigned there is no
    /// deposit, and only the receipt's pending or held share of its reserve is released.
    function refundReceipt(ExitVerifier.ReceiptLeaf calldata leaf, uint8 kind) external nonReentrant {
        if (exitStartedAt == 0) revert ExitNotStarted();
        uint64 id = leaf.depositId;
        (bool proven, bool matched) = exitVerifier.provesReceipt(exitRoot, leaf, kind);
        if (!proven) revert InvalidExitProof();
        if (!matched) {
            _requireClaimWindow();
            if (depositRefunded[id]) revert NotRefundable(id);
            // The id comes to be named: the terms attributed the receipt's principal there, and the
            // vault's deposit takes its place, its refundable part reserved to be refunded, as is the
            // pending or held reserve's share the receipt held, since nothing draws it now. At an id
            // the vault never assigned, past its count, or booked as a surplus, which no refund
            // counts, there is no deposit to refund: the receipt's share is released and the id
            // marked done.
            DepositRecord memory record = depositRecords[id];
            uint256 refundable = record.payer == address(0) ? 0 : record.amount;
            uint256 attributed = _usdcCeil(leaf.amount);
            uint256 unnamed = _unnamedReserve();
            exitUnattributed += int256(attributed) - int256(uint256(record.amount));
            exitRefundReserve = exitRefundReserve + refundable + _unnamedReserve() - unnamed
                - (kind == PENDING_DEPOSIT_LEAF ? attributed : 0);
            if (kind == HELD_DEPOSIT_LEAF) exitHeldReserve -= attributed;
            if (record.payer == address(0)) {
                depositRefunded[id] = true;
                return;
            }
        } else if (kind != PENDING_DEPOSIT_LEAF) {
            // A credited receipt the vault holds is its account's claim, and a held one's principal
            // stays held.
            revert NotRefundable(id);
        }
        _refund(id);
    }

    /// @notice Releases to `to` what the exit leaves once the claim window has closed: house capital
    /// and whatever claims did not register. Only the timelock may call it.
    function releaseHouseRemainder(address to) external onlyGovernance nonReentrant {
        if (to == address(0)) revert ZeroAddress();
        _settle();
        uint256 amount = houseRemainder;
        if (amount == 0) revert NoHouseRemainder();
        houseRemainder = 0;
        emit HouseRemainderReleased(to, amount);
        _transferExact(to, amount);
    }

    /// @notice Deposits `amount` USDC base units from the caller into the caller's trading account,
    /// which only a caller that signs with its own key can trade from.
    /// @return id The deposit's id, one more than the previous deposit's.
    function deposit(uint256 amount) external nonReentrant returns (uint256 id) {
        id = _deposit(msg.sender, amount);
    }

    /// @notice Deposits `amount` USDC base units from the caller into trading account `account`,
    /// which must be able to sign; the caller gets no claim on it.
    /// @return id The deposit's id, one more than the previous deposit's.
    function depositFor(address account, uint256 amount) external nonReentrant returns (uint256 id) {
        if (account == address(0)) revert ZeroAddress();
        id = _deposit(account, amount);
    }

    /// @notice Adds `amount` USDC base units from the caller to house capital. The caller gets no
    /// claim on it.
    /// @return id The deposit's id, one more than the previous deposit's.
    function depositToHouse(uint256 amount) external nonReentrant returns (uint256 id) {
        uint256 received = _pull(amount);
        id = _record(received, msg.sender, address(0));
        emit HouseDeposited(id, msg.sender, received);
    }

    /// @notice Books USDC the vault holds beyond its deposits less its withdrawals and distribution
    /// payments, such as a direct transfer, as house capital, at most `MAX_DEPOSIT` per call. A
    /// surplus does not pause withdrawals; until it is booked, the engine credits nobody with it. A
    /// surplus below `MIN_DEPOSIT` must be topped up first, as a deposit would be. A surplus carries
    /// no funding address, so access screening holds it rather than crediting it under the booker's
    /// name.
    /// @return id The deposit's id, one more than the previous deposit's.
    function bookSurplus() external nonReentrant returns (uint256 id) {
        _requireDepositsOpen();
        uint256 held = usdc.balanceOf(address(this)) + totalWithdrawn + distributionsPaid;
        uint256 surplus = held > totalDeposited ? held - totalDeposited : 0;
        if (surplus < MIN_DEPOSIT) revert NoSurplus(surplus);
        uint256 amount = surplus < MAX_DEPOSIT ? surplus : MAX_DEPOSIT;
        id = _record(amount, address(0), address(0));
        emit SurplusBooked(id, amount);
    }

    /// @dev Pulls `amount` from the caller and credits what arrived to trading account `account`.
    function _deposit(address account, uint256 amount) private returns (uint256 id) {
        uint256 received = _pull(amount);
        id = _record(received, msg.sender, account);
        depositAccounts[id] = account;
        emit Deposited(id, account, msg.sender, received);
    }

    /// @dev Whether `siblings`, from the root down, lead from the leaf at `key` with `valueHash` to
    /// `root` in the engine's sparse Merkle tree (`StateTree`), checked by the verifier, which holds
    /// that code so this contract stays within EIP-170's size limit.
    function _proves(bytes32 root, bytes32 key, bytes32 valueHash, bytes32[] calldata siblings)
        private
        view
        returns (bool)
    {
        return exitVerifier.provesLeaf(root, key, valueHash, siblings);
    }

    /// @dev Assigns the next deposit id to `amount` from `payer`, none for a booked surplus, records
    /// both, and the running totals through it, and counts it in `depositInputs` as a deposit to
    /// trader account `account`, or to the house when `account` is zero. `amount` is what the vault received,
    /// not what the caller asked for, and the cast to `uint96` is unchecked: a deposit asks for, and a
    /// booked surplus is capped at, `MAX_DEPOSIT`, and the collateral token delivers what it is asked, so it fits.
    function _record(uint256 amount, address payer, address account) private returns (uint256 id) {
        id = depositCount++;
        depositInputs.record(id, account, payer, amount);
        totalDeposited += amount;
        depositedThrough[id] = totalDeposited;
        // A booked surplus is recorded too, with no payer, so a held receipt the root keeps for it
        // matches it; it is never refundable.
        depositRecords[id] = DepositRecord(payer, uint96(amount));
        if (payer != address(0)) totalRefundable += amount;
        refundableThrough[id] = totalRefundable;
    }

    /// @dev Refuses deposits while paused, once checkpoints are stale, and once the exit has started.
    function _requireDepositsOpen() private view {
        if (depositsPaused) revert DepositsPaused();
        if (checkpointsStale()) revert CheckpointsStale();
        if (exitStartedAt != 0) revert ExitActive();
    }

    /// @dev Marks each of the terms' gaps below `cursor` as refundable by the exit, records in
    /// `exitUnattributed` what the terms leave unattributed of the span the exit attributes, and
    /// returns the gaps' canonical payer-funded principal, which the exit reserves. The span runs
    /// from the finalised frontier's deposit count to the cursor: below the frontier every deposit
    /// is settled. It counts booked surpluses, as the root's held receipts do, and attributes each
    /// gap at its whole principal as the vault's own records hold it: the terms' `unheld` covers
    /// only the unnamed gaps, whose principal only the engine has seen. The list is the lowest
    /// `MAX_EXIT_GAPS` ids, strictly increasing, as the engine commits it. An id at or past `cursor`
    /// is skipped: the cursor rule already refunds and reserves every deposit from it on, and past
    /// the vault's deposit count, where the cursor clamps, there is no deposit to refund.
    function _attributeSpan(uint64 cursor, ExitVerifier.ExitTerms calldata terms) private returns (uint256 refundable) {
        uint64[] calldata gaps = terms.gaps;
        if (gaps.length > MAX_EXIT_GAPS) revert InvalidExitProof();
        uint256 principal;
        uint64 previous;
        for (uint256 i; i < gaps.length; ++i) {
            uint64 id = gaps[i];
            if (i > 0 && id <= previous) revert InvalidExitProof();
            previous = id;
            if (id >= cursor) continue;
            exitRefundableGap[id] = true;
            DepositRecord memory record = depositRecords[id];
            principal += record.amount;
            if (record.payer != address(0)) refundable += record.amount;
        }
        uint256 span = (cursor == 0 ? 0 : depositedThrough[cursor - 1])
            - (terms.depositBase == 0 ? 0 : depositedThrough[terms.depositBase - 1]);
        exitUnattributed = int256(span) - int256(_usdcCeil(terms.heldReceipts) + principal);
    }

    /// @dev What the exit reserves for the deposits below the cursor no term names: the greater of the
    /// engine's estimate and the canonical principal the terms leave unattributed, so none reaches the
    /// pools.
    function _unnamedReserve() private view returns (uint256) {
        uint256 canonical = exitUnattributed > 0 ? uint256(exitUnattributed) : 0;
        return exitUnheld > canonical ? exitUnheld : canonical;
    }

    /// @dev Refuses a registration outside the claim window, or with no exit root to prove against.
    function _requireClaimWindow() private view {
        if (exitStartedAt == 0) revert ExitNotStarted();
        if (block.timestamp >= uint256(exitStartedAt) + claimWindow) revert ClaimWindowClosed();
        if (exitRoot == 0) revert NoCheckpoint();
    }

    /// @dev Adds `amount` to `account`'s exit claim.
    function _addExitClaim(address account, uint256 amount) private {
        exitClaims[account] += amount;
        totalExitClaims += amount;
        emit ExitClaimRegistered(account, amount);
    }

    /// @dev Fixes the pools once the claim window has closed: what the vault holds beyond the refunds
    /// it owes and the held principal goes first to client claims, then to distribution claims, each
    /// at most in full, and the rest to the house.
    function _settle() private {
        if (exitStartedAt == 0) revert ExitNotStarted();
        uint256 closesAt = uint256(exitStartedAt) + claimWindow;
        if (block.timestamp < closesAt) revert ClaimWindowOpen(closesAt);
        if (exitSettled) return;
        exitSettled = true;
        uint256 balance = usdc.balanceOf(address(this));
        uint256 reserved = exitRefundReserve + exitHeldReserve;
        uint256 pool = balance > reserved ? balance - reserved : 0;
        exitClientPool = Math.min(pool, totalExitClaims);
        exitDistributionPool = Math.min(pool - exitClientPool, totalExitDistributionClaims);
        houseRemainder = pool - exitClientPool - exitDistributionPool;
        emit ExitSettled(exitClientPool, exitDistributionPool, houseRemainder);
    }

    /// @dev Pays deposit `id`'s amount back to its payer, once, from the refund reserve.
    function _refund(uint256 id) private {
        DepositRecord memory record = depositRecords[id];
        if (record.payer == address(0) || depositRefunded[id]) revert NotRefundable(id);
        depositRefunded[id] = true;
        exitRefundReserve -= record.amount;
        emit DepositRefunded(id, record.payer, record.amount);
        _transferExact(record.payer, record.amount);
    }

    /// @dev Raw engine units as whole USDC base units, rounded up, and zero for a negative amount.
    function _usdcCeil(int128 raw) private pure returns (uint256) {
        if (raw <= 0) return 0;
        return (uint256(int256(raw)) + uint256(USDC_UNIT) - 1) / uint256(USDC_UNIT);
    }

    /// @dev Pulls `amount` from the caller and returns what the vault actually received.
    function _pull(uint256 amount) private returns (uint256 received) {
        _requireDepositsOpen();
        if (amount < MIN_DEPOSIT || amount > MAX_DEPOSIT) revert InvalidAmount(amount);
        uint256 before = usdc.balanceOf(address(this));
        usdc.safeTransferFrom(msg.sender, address(this), amount);
        received = usdc.balanceOf(address(this)) - before;
    }
}
