// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {StdStorage, stdStorage} from "forge-std/Test.sol";

import {OperatorRegistry} from "../../src/OperatorRegistry.sol";
import {LivenessTest} from "./LivenessTest.sol";

/// @notice A liveness deployment at the member limit, for the promotion that a strike asks for after it pauses the
/// vault. It holds these parts:
/// - every candidate that the registry takes, each with the longest hostname and handover endpoint, in one rotation set
///   with the named operator;
/// - a turn drawn and taken, and a liveness promotion onto the vault's second signer epoch;
/// - every member's key with `KEPT_VOUCHES` vouches of epochs of its own, only the last of them with an epoch that no
///   strike marked;
/// - every member's key with `StandbyLineage.MAX_DEPTH` keys of its own in its vouch chain, which the scan reads in full;
/// - every member's key but one marked as one the vault once installed. The one left out is the key that a struck
///   promotion's scan reaches last, so the scan reads every member in full before it promotes that one.
abstract contract MemberLimitTest is LivenessTest {
    using stdStorage for StdStorage;

    StdStorage internal slots;

    /// @dev Builds the member limit over `_deployLiveness`'s contracts, returning the member a struck promotion names.
    function _atTheMemberLimit() internal returns (address late) {
        OperatorRegistry.Parameters memory wide = _parameters();
        wide.maxCandidates = uint16(registry.CANDIDATE_LIMIT());
        wide.eligibilityBps = 0;
        _govern(address(registry), abi.encodeCall(OperatorRegistry.setParameters, (wide)));
        for (uint256 i = 0; i < registry.CANDIDATE_LIMIT(); ++i) {
            _longestCandidate(makeAddr(string(abi.encode("member", i))), MIN_BOND + i * 1e18, i + 1);
        }
        // The named operator takes the one place beyond the cap.
        _longestCandidate(deployerKey, MIN_BOND, 0);
        _setRotation(true);
        _closeNext();
        setId = schedule.pendingSetId();
        (, uint64 effectiveAt, address[] memory members,) = schedule.setOf(setId);
        assertEq(members.length, registry.CANDIDATE_LIMIT() + 1);
        vm.warp(effectiveAt);
        turn = _nextTurn() + 1;
        seed = keccak256("the member limit's seed");
        _relay(turn, seed);
        _draw(turn);
        vm.warp(schedule.boundary(turn));
        _beat();
        // A liveness promotion first, so the members' keys rest on an epoch the strike leaves.
        _lapse();
        schedule.promote();
        assertEq(vault.signerEpoch(), 2);
        _beat();
        _keepEveryVouch(members);
        // Every key but the last member's the scan reaches reads as one the vault once installed, which it refuses
        // after every other check, so the scan reads every member in full before it finds the one it promotes.
        late = _lastReached(members.length);
        for (uint256 i = 0; i < members.length; ++i) {
            if (members[i] == late || schedule.heldTurn(turn, members[i])) continue;
            (address key,,,,) = schedule.standbyOf(members[i]);
            slots.target(address(vault)).sig("wasSigner(address)").with_key(key).checked_write(true);
            assertEq(schedule.promotable(members[i]), address(0));
        }
    }

    /// @dev Cools the contracts a strike's promotion reads, as a strike's own transaction finds them.
    function _coolPromotion() internal {
        vm.cool(address(schedule.standbyCheck()));
        vm.cool(address(schedule.standbyCheck().lineage()));
        vm.cool(address(vault));
        vm.cool(address(vault.checkpointStore()));
        vm.cool(address(schedule));
        vm.cool(address(registry));
        vm.cool(address(logHeads));
        vm.cool(address(staking));
        vm.cool(address(vault.pqVerifier()));
        vm.cool(address(ARB));
    }

    /// @dev Registers `candidate` with the longest hostname and handover endpoint the registry takes, delegating its own
    /// stake to itself. It then registers `StandbyLineage.MAX_DEPTH` further standby keys for the candidate, each vouched
    /// for by the key before it, so the candidate's key has a chain of that many keys.
    function _longestCandidate(address candidate, uint256 stake, uint256 seed_) internal {
        _stake(candidate, stake);
        bytes memory authorization = _authorization(candidate);
        bytes memory pqAuthorization = _pqAuthorization(candidate);
        OperatorRegistry.Registration memory registration = _registration(_key(candidate), MIN_BOND, seed_);
        registration.apiHostname = string(_filled(253, "a"));
        registration.handoverEndpoint = string(_filled(512, "h"));
        vm.prank(candidate);
        registry.register(registration, authorization, pqAuthorization);
        _govern(
            address(registry),
            abi.encodeCall(OperatorRegistry.setReleaseApproval, (candidate, _digest(seed_), CONFIG, true))
        );
        _registerStandby(candidate);
        _registerChain(candidate, schedule.standbyCheck().lineage().MAX_DEPTH());
        _delegate(candidate, candidate);
    }

    function _filled(uint256 length, bytes1 fill) internal pure returns (bytes memory filled) {
        filled = new bytes(length);
        for (uint256 i = 0; i < length; ++i) {
            filled[i] = fill;
        }
    }

    /// @dev Of the members a struck promotion in `turn` may name, those that held no assignment of it, the one its scan
    /// reaches last.
    function _lastReached(uint256 count) internal view returns (address late) {
        uint16 current = schedule.turnOf(turn).position;
        uint16 weighted = schedule.MAX_DRAW_POSITIONS();
        uint256 last = (current < weighted ? weighted - 1 : current) + count;
        address[] memory reached = new address[](count);
        uint256 found;
        for (uint256 position = current + 1; position <= last; ++position) {
            address member = schedule.memberAt(setId, seed, turn, uint16(position));
            if (schedule.heldTurn(turn, member)) continue;
            bool seen;
            for (uint256 i = 0; i < found && !seen; ++i) {
                seen = reached[i] == member;
            }
            if (!seen) (reached[found++], late) = (member, member);
        }
    }
}
