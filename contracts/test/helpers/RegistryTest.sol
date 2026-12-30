// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {stdStorage, StdStorage} from "forge-std/Test.sol";
import {GovernanceTest} from "./GovernanceTest.sol";

import {CheckpointHolds} from "../../src/CheckpointHolds.sol";
import {CheckpointStore} from "../../src/CheckpointStore.sol";
import {FaultProof} from "../../src/FaultProof.sol";
import {MonkeyMinter} from "../../src/MonkeyMinter.sol";
import {MonkeyToken} from "../../src/MonkeyToken.sol";
import {OperatorRegistry} from "../../src/OperatorRegistry.sol";
import {OperatorSchedule} from "../../src/OperatorSchedule.sol";
import {Staking} from "../../src/Staking.sol";
import {Vault} from "../../src/Vault.sol";
import {MockUSDC} from "../mocks/MockUSDC.sol";
import {TEST_PQ_KEY, acceptingPqVerifier, pqSign} from "../mocks/MockPqVerifier.sol";
import {checkpointTerms} from "./CheckpointSigning.sol";
import {Vaults} from "./Vaults.sol";
import {BOND_BURN_BPS} from "./BondBurnTerms.sol";

/// @dev A stand-in for the ML-DSA-65 public key of `adminKey`'s pair: 1,952 bytes distinct per key, which the tests'
/// verifiers (`acceptingPqVerifier`, `encodingPqVerifier`) take without a blob.
function testPqKey(address adminKey) pure returns (bytes memory key) {
    key = new bytes(1952);
    bytes32 word = keccak256(abi.encode("admin ML-DSA-65 key", adminKey));
    assembly ("memory-safe") {
        mstore(add(key, 32), word)
    }
}

/// @notice A vault, MONKEY and its minter, and an operator registry with the staking contract it deploys,
/// under test parameters that are not proposed production values (#360 decides those). The vault names a
/// `FaultProof` over it as its one dispute contract, deployed just before it at the address the vault's
/// deployment takes, as the launch deployment names it.
abstract contract RegistryTest is GovernanceTest {
    using stdStorage for StdStorage;

    uint256 internal constant COOLDOWN = 10 days;
    uint256 internal constant DISTRIBUTION_EPOCH = 30 minutes;
    /// @dev Test values only.
    uint64 internal constant EPOCH = 1 days;
    uint64 internal constant FINALITY_MARGIN = 1 hours;
    uint16 internal constant ELIGIBILITY_BPS = 500;
    uint16 internal constant QUORUM_BPS = 2_000;
    uint16 internal constant MAX_CANDIDATES = 10;
    uint256 internal constant MIN_BOND = 1_000e18;
    /// @dev Test value only (#360 decides production values).
    uint64 internal constant LIVENESS = 30 days;

    bytes32 internal constant CONFIG = keccak256("candidate config");

    Vault internal vault;
    FaultProof internal faultProof;
    MonkeyMinter internal minter;
    MonkeyToken internal monkey;
    OperatorRegistry internal registry;
    Staking internal staking;
    /// @dev The storage index of the mapping `OperatorRegistry.authorizationNonce`, found once at deployment: reading a
    /// nonce through the registry would consume the prank of the call a test is about to make.
    uint256 internal nonceSlot;
    address internal deployerKey = makeAddr("deployer admin key");

    function _deployRegistry() internal {
        governance = _deployGovernance();
        MockUSDC usdc_ = new MockUSDC();
        // The fault proof names the vault the next deployment makes, which names it among its dispute contracts.
        faultProof = new FaultProof(
            Vault(vm.computeCreateAddress(address(this), vm.getNonce(address(this)) + 1)), BOND_BURN_BPS
        );
        address[] memory more = _moreDisputes();
        address[] memory disputes = new address[](1 + more.length);
        disputes[0] = address(faultProof);
        for (uint256 i; i < more.length; ++i) {
            disputes[1 + i] = more[i];
        }
        CheckpointStore.Terms memory terms = checkpointTerms();
        terms.holds = _vaultHolds();
        vault = Vaults.deploy(
            usdc_,
            makeAddr("enclave"),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            7 days,
            3 days,
            1 days,
            terms,
            disputes
        );
        require(address(faultProof.vault()) == address(vault), "the fault proof names the vault");
        minter = new MonkeyMinter(governance, 1e24, EMISSIONS_START);
        monkey = minter.monkey();
        registry = new OperatorRegistry(
            monkey,
            COOLDOWN,
            DISTRIBUTION_EPOCH,
            governance,
            OperatorRegistry.InitialOperator(deployerKey, _pqKeyId(deployerKey), _digest(0), CONFIG),
            _parameters(),
            _minimums(),
            _maximums()
        );
        staking = registry.staking();
        uint256 found =
            stdstore.target(address(registry)).sig("authorizationNonce(address)").with_key(address(1)).find();
        while (uint256(keccak256(abi.encode(address(1), nonceSlot))) != found) {
            require(++nonceSlot < 100, "authorizationNonce is not a mapping in the first slots");
        }
    }

    /// @dev The dispute contracts the vault names besides the fault proof, at addresses a suite deploys them at later:
    /// none unless a suite names some. It deploys nothing, so the vault's address stays the one predicted.
    function _moreDisputes() internal virtual returns (address[] memory) {
        return new address[](0);
    }

    /// @dev The vault's holds, at the address a suite deploys them at later: none unless a suite names them.
    function _vaultHolds() internal virtual returns (CheckpointHolds) {
        return CheckpointHolds(address(0));
    }

    /// @dev Has the timelock name the vault for the registry to follow, with no schedule: a registration checks its
    /// ML-DSA-65 half through the vault's verifier.
    function _followVault() internal {
        _govern(
            address(registry),
            abi.encodeCall(OperatorRegistry.setCustody, (address(vault), OperatorSchedule(address(0))))
        );
    }

    function _parameters() internal pure returns (OperatorRegistry.Parameters memory) {
        return OperatorRegistry.Parameters(
            EPOCH, FINALITY_MARGIN, ELIGIBILITY_BPS, QUORUM_BPS, MAX_CANDIDATES, MIN_BOND, LIVENESS
        );
    }

    function _minimums() internal pure returns (OperatorRegistry.Parameters memory) {
        return OperatorRegistry.Parameters(1 hours, 0, 0, 0, 1, 0, 1 hours);
    }

    function _maximums() internal pure returns (OperatorRegistry.Parameters memory) {
        return OperatorRegistry.Parameters(30 days, 7 days, 10_000, 10_000, 100, 1e27, 30 days);
    }

    /// @dev A 48-byte launch measurement distinct per `seed`.
    function _digest(uint256 seed) internal pure returns (bytes memory) {
        return abi.encodePacked(keccak256(abi.encode(seed)), bytes16(keccak256(abi.encode(seed, 1))));
    }

    function _release(uint256 seed) internal pure returns (bytes32) {
        return keccak256(abi.encodePacked(_digest(seed), CONFIG));
    }

    /// @dev Mints through the minter in place of a proven claim; the cap is far above test amounts.
    function _stake(address account, uint256 amount) internal {
        vm.prank(address(minter));
        monkey.mint(account, amount);
        vm.startPrank(account);
        monkey.approve(address(staking), amount);
        staking.stake(amount);
        vm.stopPrank();
    }

    /// @dev Delegates all of `account`'s undelegated stake to `candidate`.
    function _delegate(address account, address candidate) internal {
        uint256 undelegated = staking.stakes(account) - staking.delegatedStake(account);
        vm.prank(account);
        staking.delegate(candidate, undelegated);
    }

    function _registration(address adminKey, uint256 bond, uint256 seed)
        internal
        pure
        returns (OperatorRegistry.Registration memory)
    {
        return OperatorRegistry.Registration(
            adminKey,
            _pqKey(adminKey),
            address(uint160(uint256(keccak256(abi.encode("enclave", seed))))),
            bond,
            _digest(seed),
            CONFIG,
            "api.candidate.example",
            "handover.candidate.example:9443"
        );
    }

    /// @dev The admin key's private key for `candidate`: deterministic, so the derived address and
    /// its signatures hold run to run.
    function _adminKey(address candidate) internal pure returns (uint256) {
        return uint256(keccak256(abi.encode("admin key", candidate)));
    }

    /// @dev A stand-in for the ML-DSA-65 public key of `adminKey`'s pair (`testPqKey`).
    function _pqKey(address adminKey) internal pure returns (bytes memory) {
        return testPqKey(adminKey);
    }

    /// @dev The PQ key id of `adminKey`'s pair: keccak256 of `_pqKey(adminKey)`.
    function _pqKeyId(address adminKey) internal pure returns (bytes32) {
        return keccak256(testPqKey(adminKey));
    }

    /// @dev The PQ key ids of each of `adminKeys`' pairs (`_pqKeyId`), as a set names them beside the addresses.
    function _pqKeyIds(address[] memory adminKeys) internal pure returns (bytes32[] memory pqKeyIds) {
        pqKeyIds = new bytes32[](adminKeys.length);
        for (uint256 i = 0; i < adminKeys.length; ++i) {
            pqKeyIds[i] = _pqKeyId(adminKeys[i]);
        }
    }

    /// @dev The admin key's EIP-712 authorization of `candidate`'s registration, as `register` checks,
    /// signed over the hand-built digest so computing it consumes no prank.
    function _authorization(address candidate) internal view returns (bytes memory) {
        (uint8 v, bytes32 r, bytes32 s) =
            vm.sign(_adminKey(candidate), _registrationDigest(registry, candidate, _key(candidate)));
        return abi.encodePacked(r, s, v);
    }

    /// @dev The ML-DSA-65 half of `candidate`'s admin key's authorization, as `encodingPqVerifier` takes it; the
    /// accepting verifier the registry's vault names by default takes anything.
    function _pqAuthorization(address candidate) internal view returns (bytes memory) {
        address adminKey = _key(candidate);
        return pqSign(_pqKeyId(adminKey), _registrationDigest(registry, candidate, adminKey));
    }

    /// @dev The EIP-712 digest both halves of a registry's admin key pair sign, recomputed from the type and domain,
    /// for `adminKey` paired with `_pqKey(adminKey)`.
    function _registrationDigest(OperatorRegistry target, address candidate, address adminKey)
        internal
        view
        returns (bytes32)
    {
        return _registrationDigest(target, candidate, adminKey, _pqKeyId(adminKey));
    }

    /// @dev `_registrationDigest` for `adminKey` paired with the ML-DSA-65 key `pqKeyId`.
    function _registrationDigest(OperatorRegistry target, address candidate, address adminKey, bytes32 pqKeyId)
        internal
        view
        returns (bytes32)
    {
        bytes32 domain = keccak256(
            abi.encode(
                keccak256("EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)"),
                keccak256("EngineOperatorRegistry"),
                keccak256("2"),
                block.chainid,
                address(target)
            )
        );
        bytes32 structHash = keccak256(
            abi.encode(
                keccak256(
                    "RegistrationAuthorization(address candidate,address adminKey,bytes32 adminPqKeyId,uint256 nonce)"
                ),
                candidate,
                adminKey,
                pqKeyId,
                uint256(vm.load(address(target), keccak256(abi.encode(adminKey, nonceSlot))))
            )
        );
        return keccak256(abi.encodePacked(hex"1901", domain, structHash));
    }

    /// @dev Has the timelock approve release `seed` for `member`, then has `member` move to it. A move
    /// withdraws the approval of the release it leaves and is refused for the one held, so repeated moves
    /// alternate between two releases (`seed` and `seed + 1`) by `step`.
    function _moveRelease(address member, uint256 seed, uint256 step) internal {
        uint256 target = seed + (step % 2);
        vm.prank(address(governance));
        registry.setReleaseApproval(member, _digest(target), CONFIG, true);
        vm.prank(member);
        registry.setRelease(_digest(target), CONFIG);
    }

    /// @dev Stakes `stake` for `candidate`, registers it with a minimum bond and release `seed`, and
    /// has the timelock approve that release. The authorization is read before the prank: the view
    /// call would otherwise consume it.
    function _candidate(address candidate, uint256 stake, uint256 seed) internal virtual {
        _stake(candidate, stake);
        bytes memory authorization = _authorization(candidate);
        bytes memory pqAuthorization = _pqAuthorization(candidate);
        vm.prank(candidate);
        registry.register(_registration(_key(candidate), MIN_BOND, seed), authorization, pqAuthorization);
        _govern(
            address(registry),
            abi.encodeCall(OperatorRegistry.setReleaseApproval, (candidate, _digest(seed), CONFIG, true))
        );
    }

    function _key(address candidate) internal view returns (address) {
        return vm.addr(_adminKey(candidate));
    }

    /// @dev A timelock batch that installs `candidate` on release `seed` and then names that release in
    /// the vault, as the governance fallback does. The naming reverts while a drawn turn names the
    /// operator, which lasts until the installation. With `rotationOff`, the batch turns rotation off
    /// first; the runbook turns it off on its own instead, since a later draw would move the turns' end.
    function _fallbackBatch(address candidate, uint256 seed, bool rotationOff)
        internal
        view
        returns (address[] memory targets, bytes[] memory payloads)
    {
        uint256 first = rotationOff ? 1 : 0;
        (targets, payloads) = (new address[](first + 2), new bytes[](first + 2));
        if (rotationOff) {
            targets[0] = address(registry);
            payloads[0] = abi.encodeCall(OperatorRegistry.setRotation, (false));
        }
        targets[first] = address(registry);
        payloads[first] = abi.encodeCall(
            OperatorRegistry.installOperator,
            (candidate, _key(candidate), _pqKeyId(_key(candidate)), _digest(seed), CONFIG)
        );
        targets[first + 1] = address(vault);
        payloads[first + 1] = abi.encodeCall(Vault.setCurrentRelease, (_digest(seed), CONFIG));
    }

    function _setRotation(bool enabled) internal {
        _govern(address(registry), abi.encodeCall(OperatorRegistry.setRotation, (enabled)));
    }

    /// @dev Warps to the end of the open epoch unless it has already ended, and closes it.
    function _closeNext() internal returns (uint64) {
        (uint64 epochLength,,,,,,) = registry.parameters();
        uint256 endsAt = uint256(registry.openEpochStart()) + epochLength;
        if (block.timestamp < endsAt) vm.warp(endsAt);
        return registry.closeEpoch();
    }

    function _inEffect() internal view returns (address) {
        return registry.operatorInEffect().candidate;
    }
}
