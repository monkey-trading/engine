//! The calls the election scenarios make of the registry, the staking contract, MONKEY, the vault and the timelock, as
//! `contracts/src/` declares them.

use alloy::sol;

sol! {
    struct InitialOperator { address adminKey; bytes32 adminPqKeyId; bytes launchDigest; bytes32 configHash; }
    struct Parameters {
        uint64 epochLength;
        uint64 finalityMargin;
        uint16 eligibilityBps;
        uint16 quorumBps;
        uint16 maxCandidates;
        uint256 minSelfBond;
        uint64 livenessTimeout;
    }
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
    struct Operator { address candidate; address adminKey; bytes32 adminPqKeyId; bytes32 release; uint64 since; }
    struct Delegation { address candidate; uint256 amount; }
    function monkey() external view returns (address);
    function staking() external view returns (address);
    function mint(address to, uint256 amount) external;
    function approve(address spender, uint256 amount) external returns (bool);
    function stake(uint256 amount) external;
    function startUnstake(uint256 amount) external;
    function delegate(address candidate, uint256 amount) external;
    function undelegate(address candidate, uint256 amount) external;
    function redelegate(address from, address to, uint256 amount) external;
    function delegationsOf(address account) external view returns (Delegation[]);
    function register(Registration registration, bytes signature, bytes pqSignature) external;
    function setReleaseApproval(address candidate, bytes launchDigest, bytes32 configHash, bool approved) external;
    function setRotation(bool enabled) external;
    function closeEpoch() external returns (uint64);
    function setParameters(Parameters parameters) external;
    function votes(address candidate) external view returns (uint256);
    function operatorInEffect() external view returns (Operator);
    function depositToHouse(uint256 amount) external returns (uint256);
    function depositFor(address account, uint256 amount) external returns (uint256);
    function schedule(address target, uint256 value, bytes data, bytes32 predecessor, bytes32 salt, uint256 delay) external;
    function execute(address target, uint256 value, bytes payload, bytes32 predecessor, bytes32 salt) external payable;
    error SelfBondLocked(uint256 locked);
}
