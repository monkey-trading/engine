// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {LogHeads} from "../../src/LogHeads.sol";
import {OperatorRegistry} from "../../src/OperatorRegistry.sol";
import {OperatorSchedule} from "../../src/OperatorSchedule.sol";
import {SeedReceiver} from "../../src/SeedReceiver.sol";
import {Vault} from "../../src/Vault.sol";
import {MockArbSys} from "../mocks/MockArbSys.sol";
import {pqSign, standInCodeHash} from "../mocks/MockPqVerifier.sol";
import {RegistryTest} from "./RegistryTest.sol";

/// @notice A registry and vault naming each other, with a schedule over a seed receiver the test
/// relays to and the vault's log heads, deployed in November 2026 so every turn's seed epoch follows
/// mainnet's beacon genesis, and an `ArbSys` stand-in at 0x64 for the blocks a fallback seed folds in.
/// Every candidate the tests register also registers a standby key, vouched by the vault's signer, so
/// closes adopt it.
abstract contract ScheduleTest is RegistryTest {
    /// @dev Both halves of a vouch: ECDSA over the vouch digest, and ML-DSA-65 as `encodingPqVerifier` takes it.
    struct Vouch {
        bytes signature;
        bytes pqSignature;
    }

    /// Mainnet's beacon genesis time.
    uint64 internal constant GENESIS = 1606824023;
    /// 2026-11-05.
    uint256 internal constant START = 1_794_000_000;
    /// @dev Test values only: the switch budget and block time #593 and the runbook pin.
    uint64 internal constant SWITCH_BUDGET = 20;
    uint64 internal constant BLOCK_MILLIS = 250;

    address internal relay = makeAddr("relay");
    SeedReceiver internal receiver;
    OperatorSchedule internal schedule;
    LogHeads internal logHeads;

    /// @dev The private key of each address the tests sign with: the vault's first signer and every
    /// standby key.
    mapping(address signer => uint256 key) internal privateKeyOf;
    uint256 internal standbyKeys;

    function _deploySchedule() internal {
        vm.warp(START);
        if (address(0x64).code.length == 0) {
            vm.etch(address(0x64), address(new MockArbSys()).code);
            MockArbSys(address(0x64)).setBlockNumber(100_000_000);
        }
        _deployRegistry();
        receiver = new SeedReceiver(relay, GENESIS, _turnLength());
        schedule = _newSchedule();
        logHeads = schedule.logHeads();
        privateKeyOf[vault.checkpointSigner()] = uint256(keccak256(abi.encodePacked("enclave")));
        // The vault first, then the schedule, as the deployment names them.
        _govern(
            address(registry),
            abi.encodeCall(OperatorRegistry.setCustody, (address(vault), OperatorSchedule(address(0))))
        );
        _govern(address(vault), abi.encodeCall(Vault.setRegistry, (address(registry))));
        _govern(address(registry), abi.encodeCall(OperatorRegistry.setCustody, (address(vault), schedule)));
    }

    /// @dev The turn length the schedule takes from its receiver: a day, as in production.
    function _turnLength() internal pure virtual returns (uint64) {
        return 1 days;
    }

    /// @dev A schedule for the current registry and receiver, with log heads for the current vault and
    /// the test heartbeat rule.
    function _newSchedule() internal virtual returns (OperatorSchedule) {
        return new OperatorSchedule(
            registry,
            receiver,
            new LogHeads(vault),
            _liveness(),
            _livenessMinimums(),
            _livenessMaximums(),
            _fitting(_livenessMinimums(), _livenessMaximums(), SWITCH_BUDGET),
            SWITCH_BUDGET,
            BLOCK_MILLIS
        );
    }

    /// @dev 60 s slots, 30 s tolerance, five misses and 200 blocks: test values only.
    function _liveness() internal pure returns (OperatorSchedule.Liveness memory) {
        return OperatorSchedule.Liveness(60, 30, 5, 200);
    }

    function _livenessMinimums() internal pure returns (OperatorSchedule.Liveness memory) {
        return OperatorSchedule.Liveness(30, 5, 2, 10);
    }

    function _livenessMaximums() internal pure returns (OperatorSchedule.Liveness memory) {
        return OperatorSchedule.Liveness(120, 60, 9, 256);
    }

    /// @dev The least take window that bounds `lo` and `hi` and switch budget `budget` admit, as its
    /// minimum, its value and half its maximum.
    function _fitting(OperatorSchedule.Liveness memory lo, OperatorSchedule.Liveness memory hi, uint64 budget)
        internal
        pure
        returns (OperatorSchedule.TakeWindow memory)
    {
        uint16 least = uint16((budget + hi.headTolerance) / lo.heartbeatInterval + 2);
        return OperatorSchedule.TakeWindow(least, least, 2 * least);
    }

    /// @dev Registers a candidate as the registry helper does, then a fresh standby key for it.
    function _candidate(address candidate, uint256 stake, uint256 seed) internal virtual override {
        super._candidate(candidate, stake, seed);
        _registerStandby(candidate);
    }

    /// @dev Registers a fresh standby key for `candidate` on its current release, vouched by the
    /// vault's current signer, and returns it.
    function _registerStandby(address candidate) internal returns (address key) {
        key = _freshStandbyKey();
        _registerStandby(candidate, key, privateKeyOf[vault.checkpointSigner()]);
    }

    /// @dev Registers `key` for `candidate` on its current release, vouched by `voucherKey`.
    function _registerStandby(address candidate, address key, uint256 voucherKey) internal {
        uint64 expiry = uint64(block.timestamp + 1 days);
        Vouch memory vouch = _vouch(voucherKey, candidate, key, registry.candidateOf(candidate).release, 1, expiry);
        _sendStandby(candidate, key, 1, expiry, vouch);
    }

    /// @dev Registers `hops` fresh standby keys for `candidate` in turn, each vouched for by the candidate's key before
    /// it, and returns the last. Each key the chain passes through is the candidate's promotable key when it vouches,
    /// so the last key's vouch chain holds the `hops` keys before it and then the chain of the candidate's first key.
    function _registerChain(address candidate, uint256 hops) internal returns (address key) {
        key = schedule.promotable(candidate);
        for (uint256 i = 0; i < hops; ++i) {
            address next = _freshStandbyKey();
            _registerStandby(candidate, next, privateKeyOf[key]);
            key = next;
        }
    }

    /// @dev Sends `candidate`'s registration of the standby key pair `key` and `_standbyPq(key)` with `vouch`, naming
    /// the stand-in key store's code hashes for the key.
    function _sendStandby(address candidate, address key, uint64 nonce, uint64 expiry, Vouch memory vouch) internal {
        bytes32[2] memory codeHashes = _standInCodeHashes(key);
        vm.prank(candidate);
        schedule.registerStandby(key, _standbyPq(key), codeHashes, nonce, expiry, vouch.signature, vouch.pqSignature);
    }

    /// @dev The code hashes the stand-in key store records for the blob of `_standbyPq(key)`.
    function _standInCodeHashes(address key) internal pure returns (bytes32[2] memory) {
        bytes32 pqKeyId = keccak256(_standbyPq(key));
        return [standInCodeHash(pqKeyId, 0), standInCodeHash(pqKeyId, 1)];
    }

    /// @dev The stand-in ML-DSA-65 public key the tests pair with standby key `key`: 1,952 bytes, naming the key.
    function _standbyPq(address key) internal pure returns (bytes memory) {
        return bytes.concat(bytes32(uint256(uint160(key))), keccak256("stand-in ML-DSA-65 key"), new bytes(1888));
    }

    /// @dev The PQ key id the vault or the schedule holds for `voucher`: the vault's current signer epoch's, or that
    /// of the ML-DSA-65 key the tests pair with a standby key.
    function _pqKeyIdOf(address voucher) internal view returns (bytes32) {
        return voucher == vault.checkpointSigner() ? vault.checkpointSignerPq() : keccak256(_standbyPq(voucher));
    }

    /// @dev A standby key no test has used, whose private key the tests hold.
    function _freshStandbyKey() internal returns (address key) {
        uint256 secret = uint256(keccak256(abi.encode("standby key", standbyKeys++)));
        key = vm.addr(secret);
        privateKeyOf[key] = secret;
    }

    /// @dev `voucherKey`'s vouch for `candidate`'s standby key pair `key` and `_standbyPq(key)` on `release`, over the
    /// digest built by hand as the vouching enclave builds it: its ECDSA half, and its ML-DSA-65 half under the
    /// voucher's PQ key (`_pqKeyIdOf`).
    function _vouch(uint256 voucherKey, address candidate, address key, bytes32 release, uint64 nonce, uint64 expiry)
        internal
        view
        returns (Vouch memory vouch)
    {
        bytes32 digest = _vouchDigest(candidate, key, release, nonce, expiry);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(voucherKey, digest);
        vouch.signature = abi.encodePacked(r, s, v);
        vouch.pqSignature = pqSign(_pqKeyIdOf(vm.addr(voucherKey)), digest);
    }

    /// @dev The `engine.standby-vouch.v2` digest for `candidate`'s standby key pair `key` and `_standbyPq(key)` on
    /// `release`, built by hand as the vouching enclave builds it, naming the stand-in key store's code hashes.
    function _vouchDigest(address candidate, address key, bytes32 release, uint64 nonce, uint64 expiry)
        internal
        view
        returns (bytes32)
    {
        bytes32 pqKeyId = keccak256(_standbyPq(key));
        bytes memory deployment = abi.encode(
            keccak256("engine.standby-vouch.v2"), block.chainid, address(vault), address(registry), address(schedule)
        );
        bytes memory pair =
            abi.encode(candidate, key, pqKeyId, standInCodeHash(pqKeyId, 0), standInCodeHash(pqKeyId, 1));
        return keccak256(bytes.concat(deployment, pair, abi.encode(release, nonce, expiry)));
    }

    /// @dev The turn drawable now: the one whose boundary comes next.
    function _nextTurn() internal view returns (uint64) {
        return uint64((block.timestamp - schedule.boundary(0)) / schedule.turnLength() + 1);
    }

    function _relay(uint64 turn, bytes32 seed) internal {
        uint64 epoch = receiver.seedEpoch(turn);
        vm.prank(receiver.relayAlias());
        receiver.receiveSeed(turn, epoch, seed);
    }

    /// @dev Relays for `turn` a seed whose first position in set `setId` picks `member`.
    function _relayPicking(uint64 turn, uint32 setId, address member) internal returns (bytes32 seed) {
        for (uint256 i = 0;; ++i) {
            seed = keccak256(abi.encode("seed", turn, i));
            if (schedule.memberAt(setId, seed, turn, 0) == member) break;
        }
        _relay(turn, seed);
    }

    /// @dev Registers and self-delegates each of `members` with its stake and release `i + 1`, turns
    /// rotation on, closes, and warps to when the adopted set takes effect.
    function _rotate(address[] memory members, uint256[] memory stakes) internal returns (uint32 setId) {
        for (uint256 i = 0; i < members.length; ++i) {
            _candidate(members[i], stakes[i], i + 1);
            _delegate(members[i], members[i]);
        }
        _setRotation(true);
        _closeNext();
        setId = schedule.pendingSetId();
        (, uint64 effectiveAt,,) = schedule.setOf(setId);
        vm.warp(effectiveAt);
    }

    function _rotateOne(address member) internal returns (uint32) {
        (address[] memory members, uint256[] memory stakes) = _one(member);
        return _rotate(members, stakes);
    }

    function _rotateTwo(address a, address b) internal returns (uint32) {
        (address[] memory members, uint256[] memory stakes) = _two(a, b);
        return _rotate(members, stakes);
    }

    function _one(address member) internal pure returns (address[] memory members, uint256[] memory stakes) {
        members = new address[](1);
        stakes = new uint256[](1);
        (members[0], stakes[0]) = (member, 30_000e18);
    }

    function _two(address a, address b) internal pure returns (address[] memory members, uint256[] memory stakes) {
        members = new address[](2);
        stakes = new uint256[](2);
        (members[0], stakes[0], members[1], stakes[1]) = (a, 30_000e18, b, 20_000e18);
    }

    /// @dev Warps to `turn`'s draw deadline, unless past it, and draws it; for a turn with no relayed
    /// seed, the first call fixes its fallback's block, and the draw follows in the next.
    function _draw(uint64 turn) internal returns (address drawn) {
        uint64 opensAt = schedule.drawDeadline(turn);
        if (block.timestamp < opensAt) vm.warp(opensAt);
        drawn = schedule.draw(turn);
        if (drawn != address(0)) return drawn;
        _nextArbitrumBlock();
        drawn = schedule.draw(turn);
    }

    /// @dev Turn `turn`'s assignment at `position` and its revisions in order, read as the node reads them, through
    /// `assignmentHeadOf` and `revisionOf`.
    function _assignmentOf(uint64 turn, uint16 position)
        internal
        view
        returns (OperatorSchedule.Assignment memory assignment, OperatorSchedule.Revision[] memory revisions)
    {
        uint256 count;
        (assignment, count,) = schedule.assignmentHeadOf(turn, position);
        revisions = new OperatorSchedule.Revision[](count);
        for (uint256 i = 0; i < count; ++i) {
            (, revisions[i]) = schedule.revisionOf(turn, position, i);
        }
    }

    /// @dev Moves the `ArbSys` stand-in on one block.
    function _nextArbitrumBlock() internal {
        MockArbSys arbitrum = MockArbSys(address(0x64));
        arbitrum.setBlockNumber(arbitrum.arbBlockNumber() + 1);
    }
}
