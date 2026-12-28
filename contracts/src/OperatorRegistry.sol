// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {TimelockController} from "@openzeppelin-contracts/governance/TimelockController.sol";

import {OperatorSchedule} from "./OperatorSchedule.sol";
import {InputRecords} from "./InputRecords.sol";
import {RegistrationCheck} from "./RegistrationCheck.sol";
import {ReleasePrograms} from "./ReleasePrograms.sol";
import {Staking} from "./Staking.sol";
import {TurnHolding} from "./TurnHolding.sol";

/// @dev The vault the liveness clock reads: the registry asks it when a checkpoint last posted.
interface IVault {
    function lastCheckpointAt() external view returns (uint64);
    function signerEpoch() external view returns (uint64);
    function checkpointSigner() external view returns (address);
}

/// @title OperatorRegistry
/// @notice Names the operator, whose key signs the engine's admin commands, by delegated MONKEY
/// stake. Anyone may register as a candidate with a self-bond of its own stake, which the staking
/// contract this registry deploys locks while the candidate is registered and for one cooldown after
/// it leaves. A candidate is eligible once the timelock has approved its release, and while its
/// self-bond meets the minimum and it holds votes at the eligibility share of the votes of the listed
/// candidates a close may take by votes. Stake that votes for no listed candidate, undelegated or
/// delegated elsewhere, counts toward no share and no quorum.
/// @notice Anyone may close an election epoch once it has ended; while rotation is on, the close
/// moves the role in one of two modes. A registry that names a schedule rotates daily turns: each
/// close adopts a rotation set in the schedule, and the member of the turn the schedule drew names
/// the operator from the turn's boundary. A registry without one elects: while no election is
/// waiting to take effect, the close elects the eligible candidate with the most delegated stake, if
/// that is not the operator in effect and the eligible candidates hold a quorum of the votes for
/// listed candidates, seven days plus the finality margin after the close; the engine mirrors it and
/// applies the winner's admin key from then.
/// @notice Liveness, without a schedule: while rotation is on and no election waits, anyone may
/// promote the top eligible standby once the vault has had no checkpoint for
/// `parameters.livenessTimeout`. The promotion takes effect like an election, and moves the vault's
/// current release to the standby at once; the standby's registered enclave address is the only one
/// the vault's timelock-gated `setSigner` installs while rotation is on.
/// @notice Releases: a candidate moves its candidacy to a release the timelock approved for it.
/// Each release belongs to one candidate (`releaseOwner`): the first the timelock approves it for or
/// installs on it, or the deployment's operator for its own. The timelock approves or installs it for
/// no other.
/// The named operator's move is how it upgrades while rotation is on: the vault names the new
/// release at once, and the running release hands it the keys and the log.
/// @dev Not upgradeable. Rotation starts off, with the deployment's initial operator in effect, and
/// while it is off a close elects and adopts nothing. Only the timelock turns rotation on and off
/// (turning it off cancels an election not yet in effect; turns already drawn stand), names the
/// vault and the schedule, approves candidates' releases, and changes the parameters within the bounds
/// fixed at deployment. While rotation is off and no drawn turn runs, the timelock alone may also
/// install a new operator in effect (#502), the fallback for a failed operator whose key is gone, and
/// move the registry to another vault and schedule (`setCustody`). The operator in effect, a candidate
/// elected and waiting to take effect, and a member holding a turn cannot leave. An admin key is a pair,
/// a secp256k1 address and an ML-DSA-65 key, which the engine follows together. A candidate registers
/// one only with both halves' EIP-712 authorization of that candidate and pair (`RegistrationCheck`), so
/// no one can reserve a key the candidate advertised before it registers, or pair an authorization with
/// another key. A candidate's self-bond counts as the staking contract locks it now, so a
/// slash of it below the minimum leaves the candidate unqualified. `RotationChanged`, `Elected` and
/// `OperatorInstalled`, the events the engine mirrors, are counted and hashed as they are emitted
/// (`InputRecords`). The walk behind `holdsTurn` runs in a `TurnHolding` the registry deploys.
contract OperatorRegistry is InputRecords {
    /// @notice The election's adjustable values; the timelock changes them within deployment bounds.
    struct Parameters {
        /// @notice Election epoch length, in seconds.
        uint64 epochLength;
        /// @notice Added to the seven-day notice before an election or a rotation set takes effect,
        /// in seconds.
        uint64 finalityMargin;
        /// @notice A candidate's smallest share, to be eligible, of the votes of the listed candidates a
        /// close may take by votes: those with their release approved, their self-bond at the minimum
        /// and, while the registry names a schedule, a promotable standby key. In basis points; a
        /// candidate with no votes is never eligible.
        uint16 eligibilityBps;
        /// @notice The smallest share of the votes for listed candidates that the eligible candidates a
        /// close may take by votes must hold for the role to move, in basis points.
        uint16 quorumBps;
        /// @notice The most approved candidates listed at once.
        uint16 maxCandidates;
        /// @notice The smallest self-bond, in MONKEY base units.
        uint256 minSelfBond;
        /// @notice Seconds without a vault checkpoint after which anyone may promote the top
        /// eligible standby.
        uint64 livenessTimeout;
    }

    /// @notice What a candidate registers. Its admin key is a pair: `adminKey`, the secp256k1 address, and
    /// `adminPqKey`, the 1,952-byte ML-DSA-65 public key, whose keccak256 is the key's PQ key id. The release is
    /// the enclave build and config it runs: its 48-byte SEV-SNP launch measurement and the SHA-256 of its
    /// config file. The enclave is the address its enclave's key attests, which the vault's limited
    /// `setSigner` installs.
    struct Registration {
        address adminKey;
        bytes adminPqKey;
        address enclave;
        uint256 bond;
        bytes launchDigest;
        bytes32 configHash;
        string apiHostname;
        string handoverEndpoint;
    }

    /// @notice A registered candidate; `adminPqKeyId` is its admin key's PQ key id, and `release` is
    /// `keccak256(launchDigest ‖ configHash)`, as the vault names a release.
    struct Candidate {
        address adminKey;
        bytes32 adminPqKeyId;
        address enclave;
        uint256 bond;
        bytes32 release;
        /// @notice Registrations so far when this one was made, which breaks a tie in votes.
        uint64 registration;
        string apiHostname;
        string handoverEndpoint;
    }

    /// @notice The operator in effect, its admin key pair, and since when: its term starts there.
    struct Operator {
        address candidate;
        address adminKey;
        bytes32 adminPqKeyId;
        bytes32 release;
        uint64 since;
    }

    /// @notice The operator the election in effect replaced, and the handover data its candidacy
    /// registered when the election was made: the successor it hands the keys to reads this, since
    /// the incumbent's candidacy may be gone by the time the successor starts. Empty before any
    /// election has been made.
    struct HandoverSource {
        address candidate;
        bytes32 release;
        string apiHostname;
        string handoverEndpoint;
    }

    /// @notice An election that takes effect at `effectiveAt`. A promotion (`promoted`) moves
    /// the vault's release at once; an election moves it at the effective time, as #359 §10
    /// decides.
    struct Election {
        uint64 epoch;
        address candidate;
        address adminKey;
        bytes32 adminPqKeyId;
        bytes32 release;
        uint64 effectiveAt;
        bool promoted;
    }

    /// @notice The initial operator in effect: the deployment's key pair and release. Its candidate
    /// identity is its admin key's address.
    struct InitialOperator {
        address adminKey;
        bytes32 adminPqKeyId;
        bytes launchDigest;
        bytes32 configHash;
    }

    /// @notice How long after its close an election takes effect, before the finality margin: the
    /// engine's notice for an operator key rotation.
    uint256 public constant NOTICE = 7 days;

    /// @notice The largest candidate cap any parameters may set: with the one place beyond the cap the
    /// operator in effect may take, it bounds the gas of a close, which reads every candidate.
    uint256 public constant CANDIDATE_LIMIT = 100;

    /// @notice The shortest epoch while a schedule is named: with the notice, it bounds how many
    /// rotation sets wait at once, since every close adopts one.
    uint64 public constant MIN_SCHEDULED_EPOCH = 1 days;

    uint256 private constant BPS = 10_000;
    uint256 private constant MAX_HOSTNAME_BYTES = 253;
    uint256 private constant MAX_ENDPOINT_BYTES = 512;
    /// @notice The staking contract this registry deployed, whose delegations vote.
    Staking public immutable staking;

    /// @notice The contract this registry deployed to walk `holdsTurn`.
    TurnHolding public immutable turnHolding;

    /// @notice The contract this registry deployed to check an admin key pair's authorization of a
    /// registration: its digest (`RegistrationCheck.registrationDigest`) and both halves' signatures.
    RegistrationCheck public immutable registrationCheck;

    /// @notice The deployment's timelock.
    TimelockController public immutable governance;

    /// @notice The contract this registry deployed to hold each release's replay dispute guest
    /// (`ReleasePrograms.programOf`), which its timelock records.
    ReleasePrograms public immutable releasePrograms;

    /// @notice The vault whose checkpoints the liveness clock reads; set by governance after deployment,
    /// since the vault and the registry name each other (`setCustody`).
    IVault public vault;

    /// @notice The parameters in force.
    Parameters public parameters;

    /// @notice The lowest and highest value of each parameter, fixed at deployment.
    Parameters public minimums;
    Parameters public maximums;

    /// @notice Whether closes elect or adopt rotation sets, and draws run; off at deployment.
    bool public rotationSwitch;

    /// @notice The schedule whose turns name the operator; set by governance with the vault
    /// (`setCustody`), and while it is unset the registry elects.
    OperatorSchedule public schedule;

    /// @notice The election epoch now open, and when it started.
    uint64 public openEpoch;
    uint64 public openEpochStart;

    /// @notice Registered candidates whose release the timelock has approved, in no fixed order. The
    /// candidate cap, plus one place the operator in effect may take, bounds this list's length, so
    /// unapproved registrations cannot fill it and the close's scan stays bounded.
    address[] public candidateList;

    /// @notice Each registered candidate's admin key's holder, so no two share a key.
    mapping(address adminKey => address candidate) public keyHolder;

    /// @notice Each registered candidate's admin ML-DSA-65 key's holder, by PQ key id, so no two share one
    /// and no rotation set names one twice.
    mapping(bytes32 adminPqKeyId => address candidate) public pqKeyHolder;

    /// @notice The PQ key id each admin key was first registered with, which binds the address to that ML-DSA-65
    /// key for good: a re-registration of the address names the same key, so a rotation set that adopted the pair
    /// names the key its candidate holds whenever the set draws it.
    mapping(address adminKey => bytes32 adminPqKeyId) public pairedPqKeyId;

    /// @notice The nonce the admin key's next authorization is signed over: each registration under the key
    /// consumes one, so an authorization registers once and a stale one never registers again. Read by
    /// `registrationCheck`.
    mapping(address adminKey => uint256) public authorizationNonce;

    /// @notice Releases the timelock approved, keyed by `keccak256(abi.encode(candidate, release))`.
    mapping(bytes32 approval => bool approved) public releaseApproved;

    /// @notice The candidate each release belongs to, for good: the first the timelock approved it for
    /// or installed on it, or the deployment's operator for its own; zero for a release it never
    /// approved or installed. The key holder lookup (`LogHeads.keyHolder`) and `holdsTurn` name a
    /// head's release by it, so a release its candidate moved off still names that candidate. A
    /// registration binds nothing, so registering a release first holds no one else off it, and a
    /// candidate registered on another's release is never approved for it.
    mapping(bytes32 release => address candidate) public releaseOwner;

    /// @dev A rotation set a close is choosing: its first `count` members, their admin key pairs and weights.
    struct Chosen {
        address[] members;
        address[] keys;
        bytes32[] pqKeyIds;
        uint256[] weights;
        uint256 count;
    }

    Operator private current;
    Election private pending;
    /// @notice The operator the last election to take effect replaced, for its successor's handover.
    HandoverSource private source;
    mapping(address candidate => Candidate) private candidates;
    /// @notice One more than each approved candidate's index in `candidateList`: nonzero while it is
    /// registered and approved, zero when it is registered but unapproved or not registered.
    mapping(address candidate => uint256 position) private listed;
    uint64 private registrations;

    event CandidateRegistered(
        address indexed candidate,
        address indexed adminKey,
        bytes32 indexed release,
        address enclave,
        uint256 bond,
        bytes launchDigest,
        bytes32 configHash,
        string apiHostname,
        string handoverEndpoint
    );
    /// @notice `candidate` registered the admin ML-DSA-65 public key `adminPqKey`, whose PQ key id is
    /// `adminPqKeyId`, beside the address `CandidateRegistered` names.
    event AdminPqKeyRegistered(address indexed candidate, bytes32 indexed adminPqKeyId, bytes adminPqKey);
    event CandidateDeregistered(address indexed candidate);
    event CandidateEnclaveChanged(address indexed candidate, address indexed enclave);
    /// @notice `candidate`'s candidacy moved to `release`; for the operator in effect, the release
    /// the vault names while rotation is on.
    event CandidateReleaseChanged(
        address indexed candidate, bytes32 indexed release, bytes launchDigest, bytes32 configHash
    );
    event ReleaseApprovalChanged(address indexed candidate, bytes32 indexed release, bool approved);

    /// @notice Rotation turned on or off; `electionCancelled` when turning it off cancelled an
    /// election that had not yet taken effect.
    event RotationChanged(bool enabled, bool electionCancelled);

    event EpochClosed(uint64 indexed epoch);

    /// @notice The close of `epoch` elected `candidate`, whose admin key pair, `adminKey` and the ML-DSA-65 key
    /// `adminPqKeyId`, and `release` take effect at `effectiveAt`.
    /// @dev A liveness promotion emits it too, so the engine mirrors a promotion as an election.
    event Elected(
        uint64 indexed epoch,
        address indexed candidate,
        address adminKey,
        bytes32 adminPqKeyId,
        bytes32 release,
        uint64 effectiveAt
    );

    /// @notice The timelock installed `candidate`, whose admin key pair, `adminKey` and the ML-DSA-65 key
    /// `adminPqKeyId`, runs `release`, as the operator in effect: the governance fallback for a failed operator
    /// whose key is gone (#502).
    event OperatorInstalled(
        address indexed candidate, address indexed adminKey, bytes32 indexed release, bytes32 adminPqKeyId
    );

    event ParametersChanged(Parameters parameters);

    /// @notice Governance named the vault and the schedule the registry follows; a zero schedule elects.
    event CustodySet(address indexed vault, address indexed schedule);

    error ZeroAddress();
    error InvalidGovernance();
    error UnauthorizedGovernance();
    error InvalidBounds();
    error ParameterOutOfBounds();
    error InvalidLaunchDigest();
    error InvalidEndpoint();
    error AlreadyRegistered();
    error NotRegistered();
    error ReleaseNotApproved(bytes32 release);
    error CandidateCapReached(uint256 cap);
    error AdminKeyTaken(address candidate);
    error AdminPqKeyTaken(address candidate);
    error AdminKeyPaired(bytes32 adminPqKeyId);
    error NoPqKey();
    error ReleaseTaken(address candidate);
    error BondBelowMinimum(uint256 bond, uint256 minimum);
    error OperatorCannotLeave();
    error ReleaseUnchanged();
    error UnauthorizedAdminKey();
    error RotationUnchanged(bool enabled);
    error EpochNotEnded(uint256 endsAt);
    error RotationDisabled();
    error RotationActive();
    error ElectionPending();
    error VaultNotSet();
    error LivenessNotDue(uint256 dueAt);
    error NoQualifiedStandby();
    error InvalidSchedule();
    error ScheduleNamesTurns();
    error TurnsPending(uint64 until);
    error EpochTooShort(uint64 epochLength, uint64 minimum);
    error EnclaveIsStandbyKey(address enclave);
    error VaultSignerLive(address signer);

    /// @param monkey_ The MONKEY token the staking contract holds.
    /// @param cooldownSeconds_ The staking contract's unstake cooldown, in seconds, which also keeps
    /// a departed candidate's self-bond locked.
    /// @param epochSeconds_ The engine's distribution epoch length, in seconds.
    /// @param governance_ The deployment's timelock.
    /// @param initial The operator in effect until an election takes effect.
    /// @param parameters_ The parameters in force at deployment, within the bounds.
    /// @param minimums_ The lowest value of each parameter.
    /// @param maximums_ The highest value of each parameter.
    constructor(
        IERC20 monkey_,
        uint256 cooldownSeconds_,
        uint256 epochSeconds_,
        TimelockController governance_,
        InitialOperator memory initial,
        Parameters memory parameters_,
        Parameters memory minimums_,
        Parameters memory maximums_
    ) {
        if (address(governance_).code.length == 0 || governance_.getMinDelay() == 0) {
            revert InvalidGovernance();
        }
        if (initial.adminKey == address(0)) revert ZeroAddress();
        if (initial.adminPqKeyId == 0) revert NoPqKey();
        if (
            minimums_.epochLength == 0 || minimums_.livenessTimeout == 0 || minimums_.maxCandidates == 0
                || maximums_.eligibilityBps > BPS || maximums_.quorumBps > BPS
                || maximums_.maxCandidates > CANDIDATE_LIMIT
        ) revert InvalidBounds();
        minimums = minimums_;
        maximums = maximums_;
        _checkBounds(parameters_);
        parameters = parameters_;
        governance = governance_;
        staking = new Staking(monkey_, cooldownSeconds_, epochSeconds_);
        turnHolding = new TurnHolding();
        registrationCheck = new RegistrationCheck();
        releasePrograms = new ReleasePrograms(address(governance_));
        bytes32 release = _release(initial.launchDigest, initial.configHash);
        current = Operator(initial.adminKey, initial.adminKey, initial.adminPqKeyId, release, uint64(block.timestamp));
        releaseOwner[release] = initial.adminKey;
        openEpochStart = uint64(block.timestamp);
    }

    modifier onlyGovernance() {
        if (msg.sender != address(governance)) revert UnauthorizedGovernance();
        _;
    }

    /// @notice Registers the caller as a candidate, locking `registration.bond` of its stake as its
    /// self-bond, with `signature` and `pqSignature` the admin key pair's ECDSA and ML-DSA-65 authorizations
    /// of this candidate under `registrationCheck`'s digest, which names the pair, so a key is registered only
    /// for a candidate it authorized and no authorization pairs with another key. The ML-DSA-65 half is checked
    /// through the vault's verifier, which reads the key from its key store, so the key is deployed there first
    /// (`RegistrationCheck`). An admin key or ML-DSA-65 key another candidate holds is refused, and so is an admin
    /// key first registered with another ML-DSA-65 key (`pairedPqKeyId`). The candidate
    /// enters `candidateList`, and counts toward the candidate cap, once the
    /// timelock approves its release; until then it is registered but unlisted, cannot be elected, and
    /// does not count toward the cap, so unapproved registrations cannot fill it. A candidate that
    /// left may register again once its previous self-bond is free; it re-enters the list at once when
    /// its release is still approved, under the cap in force then.
    function register(Registration calldata registration, bytes calldata signature, bytes calldata pqSignature)
        external
    {
        if (candidates[msg.sender].adminKey != address(0)) revert AlreadyRegistered();
        if (registration.enclave == address(0)) revert ZeroAddress();
        _refuseStandbyKey(registration.enclave);
        bytes32 pqKeyId = _holdKeys(registration.adminKey, registration.adminPqKey, signature, pqSignature);
        _enroll(registration, pqKeyId);
    }

    /// @dev Records the caller's candidacy under `registration`, whose admin ML-DSA-65 key has PQ key id `pqKeyId`,
    /// once its keys are held: checks its bond and endpoint, locks its self-bond, and lists it when its release is
    /// approved.
    function _enroll(Registration calldata registration, bytes32 pqKeyId) private {
        if (registration.bond < parameters.minSelfBond) {
            revert BondBelowMinimum(registration.bond, parameters.minSelfBond);
        }
        _checkEndpoint(registration);
        bytes32 release = _release(registration.launchDigest, registration.configHash);
        candidates[msg.sender] = Candidate(
            registration.adminKey,
            pqKeyId,
            registration.enclave,
            registration.bond,
            release,
            registrations++,
            registration.apiHostname,
            registration.handoverEndpoint
        );
        emit CandidateRegistered(
            msg.sender,
            registration.adminKey,
            release,
            registration.enclave,
            registration.bond,
            registration.launchDigest,
            registration.configHash,
            registration.apiHostname,
            registration.handoverEndpoint
        );
        emit AdminPqKeyRegistered(msg.sender, pqKeyId, registration.adminPqKey);
        staking.lockBond(msg.sender, registration.bond);
        if (releaseApproved[keccak256(abi.encode(msg.sender, release))]) _enlist(msg.sender);
        // A release approved before this registration (or while it was away) lists it at once.
        _endKeylessRun(msg.sender);
    }

    /// @dev Checks the admin key pair `adminKey` and `adminPqKey`'s authorization of the caller's registration
    /// (`RegistrationCheck.authorized`), consumes the key's nonce, and records the caller as holding both keys,
    /// refusing either when another candidate holds it. Returns the ML-DSA-65 key's PQ key id. A key of another
    /// length than ML-DSA-65's has no blob in the key store, so the verifier refuses it.
    function _holdKeys(
        address adminKey,
        bytes calldata adminPqKey,
        bytes calldata signature,
        bytes calldata pqSignature
    ) private returns (bytes32 pqKeyId) {
        if (adminKey == address(0)) revert ZeroAddress();
        pqKeyId = keccak256(adminPqKey);
        if (!registrationCheck.authorized(msg.sender, adminKey, pqKeyId, signature, pqSignature)) {
            revert UnauthorizedAdminKey();
        }
        ++authorizationNonce[adminKey];
        bytes32 paired = pairedPqKeyId[adminKey];
        if (paired == bytes32(0)) pairedPqKeyId[adminKey] = pqKeyId;
        else if (paired != pqKeyId) revert AdminKeyPaired(paired);
        if (keyHolder[adminKey] != address(0)) revert AdminKeyTaken(keyHolder[adminKey]);
        if (pqKeyHolder[pqKeyId] != address(0)) revert AdminPqKeyTaken(pqKeyHolder[pqKeyId]);
        keyHolder[adminKey] = msg.sender;
        pqKeyHolder[pqKeyId] = msg.sender;
    }

    /// @dev Reverts when `enclave` is a standby key registered in the schedule.
    function _refuseStandbyKey(address enclave) private view {
        OperatorSchedule turns = schedule;
        if (address(turns) != address(0) && turns.standbyHolder(enclave) != address(0)) {
            revert EnclaveIsStandbyKey(enclave);
        }
    }

    /// @dev Reverts unless the registration names a nonempty, bounded endpoint.
    function _checkEndpoint(Registration calldata registration) private pure {
        uint256 hostname = bytes(registration.apiHostname).length;
        uint256 endpoint = bytes(registration.handoverEndpoint).length;
        if (hostname == 0 || hostname > MAX_HOSTNAME_BYTES || endpoint == 0 || endpoint > MAX_ENDPOINT_BYTES) {
            revert InvalidEndpoint();
        }
    }

    /// @notice Removes the caller's candidacy; its self-bond stays locked for one cooldown. The
    /// operator in effect while no turn names one, a candidate elected and waiting to take effect,
    /// and, while a turn names the operator or drawn turns run, a member that holds a turn or may hold
    /// the keys the turn in effect's member takes (`holdsTurn`) cannot leave.
    function deregister() external {
        Candidate memory registered = candidates[msg.sender];
        if (registered.adminKey == address(0)) revert NotRegistered();
        _settle();
        (Operator memory turn,,) = _turn();
        bool turnNamed = turn.candidate != address(0);
        if (
            (!turnNamed && msg.sender == current.candidate)
                || (pending.effectiveAt != 0 && msg.sender == pending.candidate)
                || _holdsRunningTurn(msg.sender, turnNamed)
        ) revert OperatorCannotLeave();
        if (listed[msg.sender] != 0) _delist(msg.sender);
        delete keyHolder[registered.adminKey];
        delete pqKeyHolder[registered.adminPqKeyId];
        delete candidates[msg.sender];
        emit CandidateDeregistered(msg.sender);
        staking.releaseBond(msg.sender);
    }

    /// @notice Updates the enclave address the caller's candidacy registers: the only address the
    /// vault's limited `setSigner` installs while rotation is on. A standby promotes with fresh
    /// enclave keys, which it registers here before the timelock installs them. Neither this nor
    /// `register` takes a standby key the schedule registered: only a promotion installs one.
    function setEnclave(address enclave) external {
        Candidate storage registered = candidates[msg.sender];
        if (registered.adminKey == address(0)) revert NotRegistered();
        if (enclave == address(0)) revert ZeroAddress();
        _refuseStandbyKey(enclave);
        registered.enclave = enclave;
        emit CandidateEnclaveChanged(msg.sender, enclave);
    }

    /// @notice Moves the caller's candidacy to the release with SEV-SNP launch measurement
    /// `launchDigest` and config SHA-256 `configHash`, which the timelock must have approved for it,
    /// so no release holds the keys without the timelock's delay. When the caller is the operator in
    /// effect, its operator release moves too: while rotation is on the vault names the new release
    /// at once, the running release hands it the keys and the log, and `syncRelease` folds the change
    /// into the vault's generation. An operator the timelock installed moves the same way. A move
    /// is one-way: the approval of each release it leaves is withdrawn — the candidacy's, and for
    /// the operator in effect the one it ran, which a deployment or an installation may have named
    /// apart from its candidacy — so moving back needs the timelock to approve it again, as naming a
    /// release does while rotation is off. A move to the release the caller already holds, as the operator in
    /// effect or as a candidate, is refused (`ReleaseUnchanged`). A candidate whose registered release was unapproved is
    /// listed again, under the candidate cap. While an election or promotion waits to take effect,
    /// neither the operator it replaces nor the candidate it names may move: the election keeps the
    /// release and the handover source it was made with. A turn member's move names the new release
    /// at once for its turn in effect and its last drawn turn, each in a new generation.
    /// @dev Each approval a move withdraws is reported as `ReleaseApprovalChanged(candidate, left,
    /// false)`. A delisted candidate's move relists it, so keeping a candidate off the list means
    /// withdrawing every release approved for it.
    function setRelease(bytes calldata launchDigest, bytes32 configHash) external {
        Candidate storage registered = candidates[msg.sender];
        if (registered.adminKey == address(0)) revert NotRegistered();
        bytes32 release = _release(launchDigest, configHash);
        if (!releaseApproved[keccak256(abi.encode(msg.sender, release))]) revert ReleaseNotApproved(release);
        _settle();
        bool operator = msg.sender == current.candidate;
        if (release == (operator ? current.release : registered.release)) revert ReleaseUnchanged();
        if (pending.effectiveAt != 0 && (operator || msg.sender == pending.candidate)) revert ElectionPending();
        _leave(msg.sender, registered.release, release);
        registered.release = release;
        if (operator) {
            _leave(msg.sender, current.release, release);
            current.release = release;
        }
        emit CandidateReleaseChanged(msg.sender, release, launchDigest, configHash);
        if (listed[msg.sender] == 0) _enlist(msg.sender);
        if (address(schedule) != address(0)) schedule.releaseMoved(msg.sender);
    }

    /// @notice Names the vault, whose checkpoints the liveness clock reads, and the schedule whose turns
    /// name the operator, together; with a schedule named, closes adopt rotation sets instead of
    /// electing. The timelock changes them only while rotation is off and no drawn turn runs, of the
    /// schedule the registry follows or of the one it names, which drew while the registry named it
    /// before, and, but to name a first schedule for the vault the registry follows, only once the
    /// guardian has retired that vault's signer: the vault reads the registry's schedule, and one that
    /// drew none of its turns has it name the release it held before them again. The vault must answer
    /// `checkpointSigner()`, as a later change reads it, and the schedule be built for this registry,
    /// over log heads that follow the vault, with an epoch of at least `MIN_SCHEDULED_EPOCH`. Until a
    /// schedule is named the registry may follow a vault alone, and elects; once one is, one stays.
    function setCustody(address vault_, OperatorSchedule schedule_) external onlyGovernance {
        if (vault_.code.length == 0) revert ZeroAddress();
        _requireIdle(schedule);
        _signerOf(IVault(vault_));
        OperatorSchedule followed = schedule;
        if (address(schedule_) != address(0)) {
            uint64 epochLength = parameters.epochLength;
            if (epochLength < MIN_SCHEDULED_EPOCH) revert EpochTooShort(epochLength, MIN_SCHEDULED_EPOCH);
            if (schedule_.registry() != this || address(schedule_.logHeads().vault()) != vault_) {
                revert InvalidSchedule();
            }
            _requireIdle(schedule_);
        } else if (address(followed) != address(0)) {
            revert InvalidSchedule();
        }
        IVault left = vault;
        if (address(left) != address(0) && (address(left) != vault_ || address(followed) != address(0))) {
            address signer = _signerOf(left);
            if (signer != address(0)) revert VaultSignerLive(signer);
        }
        vault = IVault(vault_);
        schedule = schedule_;
        emit CustodySet(vault_, address(schedule_));
    }

    /// @notice Approves, or withdraws approval of, `candidate` running the release with SEV-SNP launch
    /// measurement `launchDigest` and config SHA-256 `configHash`. Approving a registered candidate's
    /// release adds it to `candidateList` under the candidate cap; withdrawing approval removes it from
    /// the list while it stays registered. Approving another release lets the candidate move to it
    /// (`setRelease`); withdrawing it once the candidate has moved on stops a move back. An approval
    /// reverts `ReleaseTaken` for a release that belongs to another candidate (`releaseOwner`).
    function setReleaseApproval(address candidate, bytes calldata launchDigest, bytes32 configHash, bool approved)
        external
        onlyGovernance
    {
        bytes32 release = _release(launchDigest, configHash);
        if (approved) _own(candidate, release);
        releaseApproved[keccak256(abi.encode(candidate, release))] = approved;
        emit ReleaseApprovalChanged(candidate, release, approved);
        Candidate storage registered = candidates[candidate];
        // Listing follows the release the candidate holds, registered or moved to, not any other
        // release the timelock names for it.
        if (registered.adminKey == address(0) || registered.release != release) return;
        if (approved) {
            if (listed[candidate] == 0) _enlist(candidate);
            _endKeylessRun(candidate);
        } else if (listed[candidate] != 0) {
            _delist(candidate);
        }
    }

    /// @notice Turns rotation on or off. Turning it off cancels an election not yet in effect, and
    /// its handover source with it: no successor hands over while rotation is off. Turns already
    /// drawn stand.
    function setRotation(bool enabled) external onlyGovernance {
        if (enabled == rotationSwitch) revert RotationUnchanged(enabled);
        _settle();
        bool cancelled = !enabled && pending.effectiveAt != 0;
        if (cancelled) {
            delete pending;
            delete source;
        }
        rotationSwitch = enabled;
        emit RotationChanged(enabled, cancelled);
        _recordInput(RotationChanged.selector, abi.encode(enabled, cancelled));
    }

    /// @notice Sets the parameters, each within the bounds fixed at deployment, and, with a schedule
    /// named, an epoch of at least `MIN_SCHEDULED_EPOCH`. A lower candidate cap removes no listed
    /// candidate; it refuses new approvals, and approved re-registrations, until the count is under it.
    function setParameters(Parameters calldata parameters_) external onlyGovernance {
        _checkBounds(parameters_);
        if (address(schedule) != address(0) && parameters_.epochLength < MIN_SCHEDULED_EPOCH) {
            revert EpochTooShort(parameters_.epochLength, MIN_SCHEDULED_EPOCH);
        }
        parameters = parameters_;
        emit ParametersChanged(parameters_);
    }

    /// @notice Closes the latest election epoch that has ended, skipping any that ended unclosed, and
    /// adopts a rotation set or elects as the contract's rule says.
    /// @return epoch The epoch closed.
    function closeEpoch() external returns (uint64 epoch) {
        Parameters memory p = parameters;
        uint256 endsAt = uint256(openEpochStart) + p.epochLength;
        if (block.timestamp < endsAt) revert EpochNotEnded(endsAt);
        uint256 elapsed = (block.timestamp - openEpochStart) / p.epochLength;
        epoch = openEpoch + uint64(elapsed) - 1;
        openEpoch += uint64(elapsed);
        openEpochStart += uint64(elapsed * p.epochLength);
        _settle();
        emit EpochClosed(epoch);
        if (!rotationSwitch) return epoch;
        if (address(schedule) != address(0)) {
            _adopt(epoch, p);
            return epoch;
        }
        if (pending.effectiveAt != 0) return epoch;
        address winner = _winner(p);
        if (winner == address(0)) return epoch;
        _elect(epoch, winner, p, false);
    }

    /// @notice Promotes the top eligible standby after the liveness timeout: anyone may call once
    /// the vault has had no checkpoint for `parameters.livenessTimeout`. The promoted candidate
    /// becomes the pending operator in effect: the vault's current release is its at once, and its
    /// admin key takes effect at `now + NOTICE + finalityMargin`, as an election's does. The vault
    /// installs the standby's registered enclave address through its limited `setSigner` in that
    /// time. Reverts when no standby qualifies, leaving the operator in effect unchanged, and with a
    /// schedule, whose turns name the operator.
    /// @return epoch The epoch number the promotion consumes, one more than any closed or consumed.
    function promote() external returns (uint64 epoch) {
        if (address(schedule) != address(0)) revert ScheduleNamesTurns();
        if (!rotationSwitch) revert RotationDisabled();
        _settle();
        if (pending.effectiveAt != 0) revert ElectionPending();
        IVault liveness = vault;
        if (address(liveness) == address(0)) revert VaultNotSet();
        Parameters memory p = parameters;
        uint256 dueAt = uint256(liveness.lastCheckpointAt()) + p.livenessTimeout;
        if (block.timestamp < dueAt) revert LivenessNotDue(dueAt);
        address standby = _standby(p);
        if (standby == address(0)) revert NoQualifiedStandby();
        // Consume the epoch number a close would next assign, so every election and promotion the
        // engine mirrors carries a strictly increasing epoch.
        uint256 elapsed = (block.timestamp - openEpochStart) / p.epochLength;
        epoch = openEpoch + uint64(elapsed);
        openEpoch = epoch + 1;
        openEpochStart = uint64(block.timestamp);
        _elect(epoch, standby, p, true);
    }

    /// @dev Makes `candidate` the pending operator from `epoch`, taking effect seven days plus `p`'s finality
    /// margin from now, a promotion when `promoted`, with the operator it replaces as the handover source.
    function _elect(uint64 epoch, address candidate, Parameters memory p, bool promoted) private {
        Candidate storage elected = candidates[candidate];
        (address adminKey, bytes32 pqKeyId, bytes32 release) = (elected.adminKey, elected.adminPqKeyId, elected.release);
        uint64 effectiveAt = uint64(block.timestamp + NOTICE + p.finalityMargin);
        pending = Election(epoch, candidate, adminKey, pqKeyId, release, effectiveAt, promoted);
        source = _source();
        emit Elected(epoch, candidate, adminKey, pqKeyId, release, effectiveAt);
        _recordInput(Elected.selector, abi.encode(epoch, candidate, adminKey, pqKeyId, release, effectiveAt));
    }

    /// @notice Installs `candidate` with the admin key pair `adminKey` and `adminPqKeyId`, its ML-DSA-65 key's
    /// PQ key id, as the operator in effect, running the release `launchDigest`/`configHash` names: the
    /// timelock-only fallback for a failed operator whose key is gone and no election can move, since an
    /// election needs rotation on (#502). Rotation must be
    /// off — while it is on, elections, promotions and turns move the role — so a pending election is
    /// already cancelled, and every drawn turn must have ended: the installation ends the last turn's
    /// naming. The installed operator takes effect at once; the engine
    /// mirrors this with its seven-day log notice before its key signs. The handover source of the election
    /// that last replaced an operator is deleted, so a node started after rotation is turned on again
    /// names no operator that no longer holds the keys. No candidacy changes: the
    /// replaced operator keeps its release, approvals and listing, and the installed candidate,
    /// when registered, keeps its own and moves with `setRelease` like any operator in effect. Reverts
    /// `ReleaseTaken` for a release that belongs to another candidate (`releaseOwner`).
    /// @dev The replaced operator's later moves change only its candidacy, never the vault's release.
    function installOperator(
        address candidate,
        address adminKey,
        bytes32 adminPqKeyId,
        bytes calldata launchDigest,
        bytes32 configHash
    ) external onlyGovernance {
        _requireIdle(schedule);
        if (candidate == address(0) || adminKey == address(0)) revert ZeroAddress();
        if (adminPqKeyId == 0) revert NoPqKey();
        bytes32 release = _release(launchDigest, configHash);
        _own(candidate, release);
        current = Operator(candidate, adminKey, adminPqKeyId, release, uint64(block.timestamp));
        delete source;
        emit OperatorInstalled(candidate, adminKey, release, adminPqKeyId);
        _recordInput(OperatorInstalled.selector, abi.encode(candidate, adminKey, release, adminPqKeyId));
    }

    /// @notice The operator in effect: the member of the schedule's turn while it names one, else
    /// the last election once its time has come, or before it the operator it replaces.
    function operatorInEffect() external view returns (Operator memory) {
        (Operator memory turn,,) = _turn();
        return turn.candidate != address(0) ? turn : _inEffect();
    }

    /// @notice The operator the vault names while rotation is on: the member of the schedule's turn
    /// from its boundary, while it names one; else a pending promotion from the moment it is made, a
    /// pending election from its effective time, else the operator in effect. A node's hostname and
    /// release checks read this, not `operatorInEffect`: the vault names a promoted standby's release
    /// at once, while the promoted key takes effect only after its notice.
    function namedOperator() external view returns (Operator memory) {
        return _named();
    }

    /// @notice Whether the vault follows this registry's operator: while the switch is on, and while
    /// a drawn turn names the operator after it turns off.
    function rotationEnabled() external view returns (bool) {
        (Operator memory turn,,) = _turn();
        return rotationSwitch || turn.candidate != address(0);
    }

    /// @notice The generation of the turn that names the operator, zero when no turn does.
    function operatorGeneration() external view returns (uint64 generation) {
        (, generation,) = _turn();
    }

    /// @notice What the vault reads in one call: `rotationEnabled`, `operatorRelease`, the
    /// `operatorGeneration`, and when the schedule's turn that started last ends, zero before any.
    function rotationState() external view returns (bool enabled, bytes32 release, uint64 generation, uint64 until) {
        Operator memory turn;
        (turn, generation, until) = _turn();
        enabled = rotationSwitch || turn.candidate != address(0);
        release = turn.candidate != address(0) ? turn.release : _elected().release;
    }

    /// @notice The enclave address the named operator's candidate registered: the only address the
    /// vault's limited `setSigner` installs while rotation is on. A promotion names its candidate
    /// at once; an election names the winner only from its effective time. Zero when the named
    /// operator is not a registered candidate.
    function operatorEnclave() external view returns (address) {
        return candidates[_named().candidate].enclave;
    }

    /// @notice The release the vault names while rotation is on: the named operator's. A promoted
    /// standby's enclave unseals only under the release it runs, so a promotion names it at once;
    /// an election's release moves at its effective time, as #359 §10 decides; the operator in
    /// effect's `setRelease` moves it at once.
    function operatorRelease() external view returns (bytes32) {
        return _named().release;
    }

    /// @notice The operator the election in effect replaced, and the handover data its candidacy
    /// registered when the election was made: the successor connects at `handoverEndpoint` to take
    /// the keys (#44), from the moment the election exists, without a transaction to settle it.
    /// Empty before any election has been made, and when the replaced operator was never a
    /// registered candidate, so its endpoint was never on chain; the runbook registers the
    /// operator in effect as a candidate.
    function handoverSource() external view returns (HandoverSource memory) {
        return source;
    }

    /// @notice Whether `candidate` holds a turn of the schedule, or may hold the keys the turn in
    /// effect's member takes; `deregister` refuses such a member while turns run. `TurnHolding.holdsTurn` walks
    /// the turns. False without a schedule.
    function holdsTurn(address candidate) public view returns (bool) {
        OperatorSchedule turns = schedule;
        if (address(turns) == address(0)) return false;
        return turnHolding.holdsTurn(turns, current.since, candidate);
    }

    /// @dev `vault_`'s signer, zero once the guardian has retired it.
    function _signerOf(IVault vault_) private view returns (address) {
        return vault_.checkpointSigner();
    }

    /// @dev Refuses while rotation is on or a drawn turn of `turns` runs.
    function _requireIdle(OperatorSchedule turns) private view {
        if (rotationSwitch) revert RotationActive();
        if (address(turns) != address(0)) {
            uint64 until = turns.turnsRunUntil();
            if (until > block.timestamp) revert TurnsPending(until);
        }
    }

    /// @dev The operator in effect, pending one settled.
    function _inEffect() private view returns (Operator memory) {
        if (pending.effectiveAt != 0 && block.timestamp >= pending.effectiveAt) {
            return
                Operator(
                    pending.candidate, pending.adminKey, pending.adminPqKeyId, pending.release, pending.effectiveAt
                );
        }
        return current;
    }

    /// @dev The handover data of the operator in effect now: the operator a new election names
    /// replaces, snapshotted when the election is made, since the incumbent's candidacy may be
    /// gone by the time the successor starts.
    function _source() private view returns (HandoverSource memory) {
        Candidate memory leaving = candidates[current.candidate];
        return HandoverSource(current.candidate, current.release, leaving.apiHostname, leaving.handoverEndpoint);
    }

    /// @dev The operator the vault names while rotation is on: the turn's member while a turn names
    /// one, else as `_elected`.
    function _named() private view returns (Operator memory) {
        (Operator memory turn,,) = _turn();
        return turn.candidate != address(0) ? turn : _elected();
    }

    /// @dev The schedule's turn that started last, and when it ends: its member and generation while
    /// it names the operator, which it does until an installation after its end, zeros otherwise.
    function _turn() private view returns (Operator memory named, uint64 generation, uint64 until) {
        OperatorSchedule turns = schedule;
        if (address(turns) == address(0)) return (named, 0, 0);
        address candidate;
        uint64 since;
        (candidate, generation, since, until) = turns.namedAt(uint64(block.timestamp));
        if (candidate == address(0) || current.since >= until) return (named, 0, until);
        Candidate storage member = candidates[candidate];
        named = Operator(candidate, member.adminKey, member.adminPqKeyId, member.release, since);
    }

    /// @dev Whether `candidate` holds a turn while turns still matter: a turn names the operator
    /// (`turnNamed`), or a drawn turn has not ended. After an installation past the last turn's end
    /// neither holds.
    function _holdsRunningTurn(address candidate, bool turnNamed) private view returns (bool) {
        OperatorSchedule turns = schedule;
        if (address(turns) == address(0)) return false;
        return (turnNamed || turns.turnsRunUntil() > block.timestamp) && holdsTurn(candidate);
    }

    /// @dev The operator elections name: a pending promotion from the moment it is made, a pending
    /// election from its effective time, else the operator in effect.
    function _elected() private view returns (Operator memory) {
        if (pending.effectiveAt != 0 && (pending.promoted || block.timestamp >= pending.effectiveAt)) {
            return
                Operator(
                    pending.candidate, pending.adminKey, pending.adminPqKeyId, pending.release, pending.effectiveAt
                );
        }
        return current;
    }

    /// @notice The election waiting to take effect, or a zero election when none is.
    function pendingElection() external view returns (Election memory election) {
        if (block.timestamp < pending.effectiveAt) election = pending;
    }

    /// @notice Whether the election waiting to take effect is a liveness promotion: only a
    /// promotion moves the release at once and admits a standby's takeover; an ordinary election
    /// takes effect at its time without one.
    function pendingPromotion() external view returns (bool) {
        return pending.effectiveAt != 0 && pending.promoted;
    }

    /// @notice `candidate`'s registration, zero when it is not registered.
    function candidateOf(address candidate) external view returns (Candidate memory) {
        return candidates[candidate];
    }

    /// @notice `candidate`'s registered release, zero when it is not registered: one word of its registration, which
    /// the schedule reads for each member a promotion scans, whatever the length of its hostname and endpoint.
    function releaseOf(address candidate) external view returns (bytes32) {
        return candidates[candidate].release;
    }

    /// @notice How many approved candidates are registered.
    function candidateCount() external view returns (uint256) {
        return candidateList.length;
    }

    /// @notice Whether `candidate` is registered and its release approved, which a drawn member needs.
    function isListed(address candidate) external view returns (bool) {
        return listed[candidate] != 0;
    }

    /// @notice Whether `candidate` would count in a close with the quorum now: registered, its release
    /// approved, its self-bond at the minimum, and with votes at the eligibility share of the votes of the
    /// listed candidates a close may take by votes: each with its release approved, its self-bond at the
    /// minimum and, while the registry names a schedule, a promotable standby key.
    function isEligible(address candidate) external view returns (bool) {
        Parameters memory p = parameters;
        (, uint256 base) = _votes(p);
        return listed[candidate] != 0 && _eligible(candidate, staking.votes(candidate), base, p);
    }

    /// @dev The eligible candidate with the most votes, the earlier registration on a tie, when the
    /// role moves to it: it is not the operator in effect, and the eligible candidates' votes reach the
    /// quorum share of the votes for listed candidates (`_votes`). The zero address otherwise. The
    /// operator in effect serves no minimum term: it keeps the role on a tie in votes only when it
    /// registered first.
    function _winner(Parameters memory p) private view returns (address winner) {
        (uint256 listedVotes, uint256 base) = _votes(p);
        uint256 eligibleVotes;
        (winner, eligibleVotes) = _top(p, base, address(0));
        if (winner == current.candidate || eligibleVotes * BPS < uint256(p.quorumBps) * listedVotes) {
            return address(0);
        }
    }

    /// @dev The votes delegated to listed candidates, and `base`, the votes of those a close may take by
    /// votes: each with its release approved, its self-bond at the minimum and, while the registry names a
    /// schedule, a promotable standby key. Eligibility is a share of `base` and the quorum of
    /// `listedVotes`, so stake that votes for no listed candidate, undelegated or delegated elsewhere,
    /// moves neither, and votes for a candidate a close cannot take by votes move only the quorum.
    function _votes(Parameters memory p) private view returns (uint256 listedVotes, uint256 base) {
        OperatorSchedule turns = schedule;
        for (uint256 i = 0; i < candidateList.length; ++i) {
            address candidate = candidateList[i];
            uint256 votes = staking.votes(candidate);
            listedVotes += votes;
            if (_qualified(candidate, p) && (address(turns) == address(0) || turns.promotable(candidate) != address(0)))
            {
                base += votes;
            }
        }
    }

    /// @dev Adopts in the schedule the rotation set the close of `epoch` makes, to take effect seven days
    /// plus the finality margin from now. The quorum counts only the votes of the eligible listed
    /// candidates holding a promotable standby key, as a share of the votes for listed candidates
    /// (`_votes`). Without it the close takes no one by votes and measures no member against the votes of
    /// others: the set is the latest adopted set less the members no longer qualified (`_qualified`), with
    /// no votes, or registered under another admin key. With it the set is those with votes, by their
    /// votes, and the
    /// members of the latest set still eligible under their adopted keys but between standby keys,
    /// unless sets have carried them with none since an epoch length ago or longer with no promotable
    /// key held since (`OperatorSchedule.carryWithoutKey`): a member upgrading its release keeps its
    /// place for at least one close and one epoch length, however soon a late close's successor follows
    /// it, and a quorum then carries it no further until it holds a key again. Each weight a set carries
    /// is at most the member's votes now, and a member with none leaves.
    function _adopt(uint64 epoch, Parameters memory p) private {
        uint256 listedCount = candidateList.length;
        Chosen memory chosen = Chosen(
            new address[](listedCount),
            new address[](listedCount),
            new bytes32[](listedCount),
            new uint256[](listedCount),
            0
        );
        (uint256 listedVotes, uint256 base) = _keyed(p, chosen);
        bool quorum = _share(base, p, chosen) * BPS >= uint256(p.quorumBps) * listedVotes;
        if (!quorum) chosen.count = 0;
        _carry(base, p, quorum, chosen);
        (address[] memory members, address[] memory keys, bytes32[] memory pqKeyIds, uint256[] memory weights) =
            (chosen.members, chosen.keys, chosen.pqKeyIds, chosen.weights);
        uint256 count = chosen.count;
        assembly ("memory-safe") {
            mstore(members, count)
            mstore(keys, count)
            mstore(pqKeyIds, count)
            mstore(weights, count)
        }
        schedule.adopt(
            epoch, uint64(block.timestamp + NOTICE + p.finalityMargin), members, keys, pqKeyIds, weights, quorum
        );
    }

    /// @dev Adds to `chosen` the listed candidates a close may take by votes that have votes, by their
    /// votes, and returns the votes for listed candidates and the votes of those it may take, as `_votes`
    /// does, reading each candidate's standby key once.
    function _keyed(Parameters memory p, Chosen memory chosen)
        private
        view
        returns (uint256 listedVotes, uint256 base)
    {
        for (uint256 i = 0; i < candidateList.length; ++i) {
            address candidate = candidateList[i];
            uint256 votes = staking.votes(candidate);
            listedVotes += votes;
            if (!_qualified(candidate, p) || schedule.promotable(candidate) == address(0)) continue;
            base += votes;
            Candidate storage registered = candidates[candidate];
            if (votes > 0) _add(chosen, candidate, registered.adminKey, registered.adminPqKeyId, votes);
        }
    }

    /// @dev Keeps in `chosen`, in order, the candidates whose weight reaches the eligibility share of
    /// `base` votes under `p`, and returns their votes.
    function _share(uint256 base, Parameters memory p, Chosen memory chosen) private pure returns (uint256 kept) {
        uint256 count = chosen.count;
        chosen.count = 0;
        for (uint256 i = 0; i < count; ++i) {
            uint256 weight = chosen.weights[i];
            if (weight * BPS < uint256(p.eligibilityBps) * base) continue;
            kept += weight;
            _add(chosen, chosen.members[i], chosen.keys[i], chosen.pqKeyIds[i], weight);
        }
    }

    /// @dev Adds to `chosen` each member of the latest set the close carries, in that set's order: one
    /// still listed under the admin key the set adopted, with the ML-DSA-65 key it registered, qualified and
    /// with votes, and with `quorum` only one eligible against `base` votes with no promotable standby key,
    /// which a quorum does not adopt by
    /// votes, that the schedule carries (`carryWithoutKey`). Below the quorum the close takes no one by
    /// votes, so it measures no member against the votes of others. Its weight is the lesser of its weight
    /// there and its votes now.
    function _carry(uint256 base, Parameters memory p, bool quorum, Chosen memory chosen) private {
        uint32 latest = schedule.setCount();
        uint256 below = 0;
        for (uint256 j = 0;; ++j) {
            OperatorSchedule.Member memory member = schedule.memberOf(latest, j);
            if (member.candidate == address(0)) break;
            (address candidate, address adminKey, uint256 weight) =
                (member.candidate, member.adminKey, member.cumulative - below);
            below = member.cumulative;
            uint256 cast = staking.votes(candidate);
            if (listed[candidate] == 0 || candidates[candidate].adminKey != adminKey) continue;
            if (!_eligible(candidate, cast, quorum ? base : 0, p)) continue;
            bool keyless = schedule.promotable(candidate) == address(0);
            if (quorum && !keyless) continue;
            if (cast < weight) weight = cast;
            if (keyless && !schedule.carryWithoutKey(candidate, quorum, p.epochLength)) continue;
            _add(chosen, candidate, adminKey, candidates[candidate].adminPqKeyId, weight);
        }
    }

    /// @dev Appends `candidate` under the admin key pair `adminKey` and `pqKeyId` with `weight` to `chosen`.
    function _add(Chosen memory chosen, address candidate, address adminKey, bytes32 pqKeyId, uint256 weight)
        private
        pure
    {
        uint256 at = chosen.count++;
        (chosen.members[at], chosen.keys[at], chosen.pqKeyIds[at], chosen.weights[at]) =
        (candidate, adminKey, pqKeyId, weight);
    }

    /// @dev The eligible candidate with the most votes, the earlier registration on a tie, other
    /// than the operator in effect: the standby the liveness rule promotes. Unlike `_winner`, no
    /// quorum: the incumbent has failed, so any eligible standby serves.
    function _standby(Parameters memory p) private view returns (address standby) {
        (, uint256 base) = _votes(p);
        (standby,) = _top(p, base, current.candidate);
    }

    /// @dev The listed candidate other than `passed` eligible under `p` against `base` votes with the most
    /// votes, the earlier registration on a tie, zero when none is, and the votes of every eligible
    /// candidate other than `passed`.
    function _top(Parameters memory p, uint256 base, address passed)
        private
        view
        returns (address top, uint256 eligibleVotes)
    {
        uint256 best = 0;
        uint64 earliest = 0;
        for (uint256 i = 0; i < candidateList.length; ++i) {
            address candidate = candidateList[i];
            if (candidate == passed) continue;
            uint256 cast = staking.votes(candidate);
            if (!_eligible(candidate, cast, base, p)) continue;
            eligibleVotes += cast;
            uint64 registration = candidates[candidate].registration;
            if (top == address(0) || cast > best || (cast == best && registration < earliest)) {
                (top, best, earliest) = (candidate, cast, registration);
            }
        }
    }

    /// @dev Whether registered `candidate`, with `cast` votes of `base`, is eligible under `p`: qualified
    /// (`_qualified`), with votes, and at the eligibility share of `base`.
    function _eligible(address candidate, uint256 cast, uint256 base, Parameters memory p) private view returns (bool) {
        return cast != 0 && cast * BPS >= uint256(p.eligibilityBps) * base && _qualified(candidate, p);
    }

    /// @dev Whether registered `candidate`'s release is approved and the self-bond the staking contract locks for
    /// it now at the minimum under `p`.
    function _qualified(address candidate, Parameters memory p) private view returns (bool) {
        return staking.lockedBond(candidate) >= p.minSelfBond
            && releaseApproved[keccak256(abi.encode(candidate, candidates[candidate].release))];
    }

    /// @dev Tells the schedule, if one is named, that `candidate` may hold a promotable standby key again.
    function _endKeylessRun(address candidate) private {
        if (address(schedule) != address(0)) schedule.endKeylessRun(candidate);
    }

    /// @dev Makes an election whose time has come the operator in effect.
    function _settle() private {
        if (pending.effectiveAt == 0 || block.timestamp < pending.effectiveAt) return;
        current =
            Operator(pending.candidate, pending.adminKey, pending.adminPqKeyId, pending.release, pending.effectiveAt);
        delete pending;
    }

    /// @dev Reverts unless each of `p`'s values is within the deployment's bounds.
    function _checkBounds(Parameters memory p) private view {
        Parameters memory lo = minimums;
        Parameters memory hi = maximums;
        if (
            p.epochLength < lo.epochLength || p.epochLength > hi.epochLength || p.finalityMargin < lo.finalityMargin
                || p.finalityMargin > hi.finalityMargin || p.eligibilityBps < lo.eligibilityBps
                || p.eligibilityBps > hi.eligibilityBps || p.quorumBps < lo.quorumBps || p.quorumBps > hi.quorumBps
                || p.maxCandidates < lo.maxCandidates || p.maxCandidates > hi.maxCandidates
                || p.minSelfBond < lo.minSelfBond || p.minSelfBond > hi.minSelfBond
                || p.livenessTimeout < lo.livenessTimeout || p.livenessTimeout > hi.livenessTimeout
        ) revert ParameterOutOfBounds();
    }

    /// @dev Adds registered `candidate` to `candidateList`, refusing a full approved cap. Only
    /// approved candidates count toward the cap, so unapproved registrations cannot fill it. The
    /// operator in effect may take one place beyond it, so a full list never blocks its listing,
    /// and with it its upgrade — unless an operator an installation replaced took that place
    /// first: the list stays bounded at the cap plus one, and the timelock frees a place by
    /// withdrawing an approval or raising the cap. The exemption reads the pending-or-current
    /// operator, not the settled `current`: an election past its time that nobody settled yet has
    /// already moved the operator in effect, and entry points that enlist do not settle first.
    function _enlist(address candidate) private {
        Parameters memory p = parameters;
        uint256 places = uint256(p.maxCandidates) + (candidate == _named().candidate ? 1 : 0);
        if (candidateList.length >= places) revert CandidateCapReached(p.maxCandidates);
        candidateList.push(candidate);
        listed[candidate] = candidateList.length;
    }

    /// @dev Withdraws `candidate`'s approval of `left`, a release its move to `release` leaves,
    /// reporting the withdrawal when there was an approval to withdraw.
    function _leave(address candidate, bytes32 left, bytes32 release) private {
        bytes32 key = keccak256(abi.encode(candidate, left));
        if (left == release || !releaseApproved[key]) return;
        delete releaseApproved[key];
        emit ReleaseApprovalChanged(candidate, left, false);
    }

    /// @dev Makes `release` belong to `candidate`, reverting when it belongs to another.
    function _own(address candidate, bytes32 release) private {
        address owner = releaseOwner[release];
        if (owner != address(0) && owner != candidate) revert ReleaseTaken(owner);
        releaseOwner[release] = candidate;
    }

    /// @dev Removes `candidate` from `candidateList`, keeping it registered.
    function _delist(address candidate) private {
        uint256 position = listed[candidate];
        address last = candidateList[candidateList.length - 1];
        candidateList[position - 1] = last;
        listed[last] = position;
        candidateList.pop();
        delete listed[candidate];
    }

    /// @dev The vault's name for a release: `keccak256` of its 48-byte launch measurement and its
    /// config's SHA-256.
    function _release(bytes memory launchDigest, bytes32 configHash) private pure returns (bytes32) {
        if (launchDigest.length != 48) revert InvalidLaunchDigest();
        return keccak256(abi.encodePacked(launchDigest, configHash));
    }
}
