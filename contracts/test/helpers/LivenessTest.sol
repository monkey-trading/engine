// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {StdStorage, stdStorage} from "forge-std/Test.sol";

import {LogHeads, hybridHeadDigest} from "../../src/LogHeads.sol";
import {OperatorSchedule} from "../../src/OperatorSchedule.sol";
import {PqVerifier} from "../../src/PqVerifier.sol";
import {MockArbSys} from "../mocks/MockArbSys.sol";
import {encodingPqVerifier, pqSign} from "../mocks/MockPqVerifier.sol";
import {ScheduleTest} from "./ScheduleTest.sol";

/// @notice A daily turn naming the operator, drawn from a set of four members with standby keys, with
/// an `ArbSys` stand-in at 0x64 whose block number the tests move apart from `block.number`, and
/// helpers that sign `engine.log-head.v2` heads, witness slots and lapse the operator.
abstract contract LivenessTest is ScheduleTest {
    using stdStorage for StdStorage;

    MockArbSys internal constant ARB = MockArbSys(address(0x64));
    uint64 internal constant INTERVAL = 60;
    uint64 internal constant MISSES = 5;
    /// @dev An ML-DSA-65 half for the tests that keep the vault's accepting verifier, which takes anything.
    bytes internal constant UNCHECKED_PQ = "unchecked ML-DSA-65 half";
    /// @dev The store's slots `_keepEveryVouch` writes struck flags into.
    StdStorage private struckSlots;

    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");
    address internal carol = makeAddr("carol");
    address internal dave = makeAddr("dave");
    address internal confirmer = makeAddr("confirmer");

    uint32 internal setId;
    /// @dev The turn the tests run in, and its seed.
    uint64 internal turn;
    bytes32 internal seed;

    function _deployLiveness() internal {
        vm.etch(address(ARB), address(new MockArbSys()).code);
        ARB.setBlockNumber(100_000_000);
        _deploySchedule();
    }

    /// @dev Adopts alice, bob, carol and dave, weighted 4:3:2:1, draws `turn` with a seed whose first
    /// positions pick `order`, and warps to its boundary, from which it names the operator. Turn
    /// `turn + 1`'s seed picks alice first.
    function _startTurn(address[] memory order) internal {
        _startTurn(order, alice);
    }

    /// @dev `_startTurn(order)`, with the turn after it drawable for `next`.
    function _startTurn(address[] memory order, address next) internal {
        address[] memory members = new address[](4);
        uint256[] memory stakes = new uint256[](4);
        (members[0], members[1], members[2], members[3]) = (alice, bob, carol, dave);
        (stakes[0], stakes[1], stakes[2], stakes[3]) = (40_000e18, 30_000e18, 20_000e18, 10_000e18);
        setId = _rotate(members, stakes);
        turn = _nextTurn() + 1;
        seed = _relayOrder(turn, order);
        _relayPicking(turn + 1, setId, next);
        _draw(turn);
        vm.warp(schedule.boundary(turn));
    }

    /// @dev `_startTurn` with alice at position 0.
    function _startTurn() internal {
        address[] memory order = new address[](1);
        order[0] = alice;
        _startTurn(order);
    }

    /// @dev Relays for `turn` a seed whose first positions in the set pick `order`.
    function _relayOrder(uint64 at, address[] memory order) internal returns (bytes32 found) {
        for (uint256 i = 0;; ++i) {
            found = keccak256(abi.encode("ordered seed", at, i));
            bool matches = true;
            for (uint16 p = 0; p < order.length && matches; ++p) {
                matches = schedule.memberAt(setId, found, at, p) == order[p];
            }
            if (matches) break;
        }
        _relay(at, found);
    }

    /// @dev The member `promote` names now by the rule, walked independently over `memberAt`: of the
    /// positions after the current one, through one whole scan past the later of the weighted positions
    /// and the current one, whose member the registry lists under its adopted key and that holds a
    /// promotable standby key, the first that never held the turn's keys and is not the key holder,
    /// whether or not it held an assignment; else the first that is the key holder holding no assignment,
    /// or a holder a promotion moved past holding none.
    function _expectedPromotion() internal view returns (uint16 position, address member) {
        OperatorSchedule.Turn memory current = schedule.turnOf(turn);
        (,, address[] memory candidates,) = schedule.setOf(setId);
        uint256 weighted = schedule.MAX_DRAW_POSITIONS();
        uint256 end = (current.position < weighted ? weighted : uint256(current.position) + 1) + candidates.length;
        address holder = _keyHolder();
        for (uint256 pass = 0; pass < 2; ++pass) {
            for (position = current.position + 1; position < end; ++position) {
                member = schedule.memberAt(setId, seed, turn, position);
                bool assigned = schedule.heldTurn(turn, member);
                bool keys = schedule.heldKeys(turn, member);
                bool holds = member == holder;
                bool ranked = pass == 0 ? !keys && !holds : !assigned && (keys != holds);
                if (
                    ranked && registry.isListed(member) && registry.keyHolder(_key(member)) == member
                        && schedule.promotable(member) != address(0)
                ) return (position, member);
            }
        }
        return (0, address(0));
    }

    /// @dev `OperatorSchedule.Turn.reason` for a promotion.
    uint8 internal constant REASON_PROMOTED = 2;

    /// @dev The key holder the rule names, restated over the schedule's and the log heads' public reads (it
    /// restates `LogHeads.keyHolder`, so the suites that use it check the order a promotion walks, and
    /// `FirstTurnHolder.t.sol` checks the holder itself): while the epoch's newest head is a v2 head signed
    /// since `registryTurn` began, the candidate its release belongs to; else, walking back from
    /// the turn in effect over turns whose latest assignment is neither latched nor a promotion, the member
    /// of the first that is; in a turn the signer epoch began in, the member a skip passed holding the keys,
    /// or its member; else the source of `registryTurn`.
    function _keyHolder() internal view returns (address holder) {
        uint64 epoch = vault.signerEpoch();
        uint64 first = schedule.registryTurn();
        bytes32 release = logHeads.headRelease(epoch);
        (,, uint64 signedAt,,) = logHeads.heads(epoch);
        if (release != 0 && signedAt >= uint256(schedule.boundary(first)) * 1000) {
            return registry.releaseOwner(release);
        }
        uint64 since = vault.signerSince();
        (uint64 at, OperatorSchedule.Turn memory walked) = schedule.turnAt(uint64(block.timestamp));
        while (true) {
            (uint64 latchedAt,,,,) = logHeads.latches(at, walked.position);
            if (walked.reason == REASON_PROMOTED || latchedAt != 0) return walked.candidate;
            if (since >= schedule.boundary(at)) {
                holder = schedule.skippedHolder(epoch);
                return holder == address(0) ? walked.candidate : holder;
            }
            holder = walked.source;
            if (at == first) return holder;
            at = walked.prior;
            walked = schedule.turnOf(at);
        }
    }

    function _slot() internal view returns (uint64) {
        return uint64(block.timestamp) / INTERVAL;
    }

    /// @dev Warps `offset` seconds into the next slot and moves the Arbitrum block on by `blocks`.
    function _nextSlot(uint256 offset, uint256 blocks) internal {
        vm.warp((uint256(_slot()) + 1) * INTERVAL + offset);
        ARB.setBlockNumber(ARB.arbBlockNumber() + blocks);
    }

    /// @dev Witnesses the current slot and each of the next `count - 1`, ten seconds into each, so the
    /// clock ends in the last slot witnessed.
    function _witnessFromNow(uint256 count) internal {
        for (uint256 i = 0; i < count; ++i) {
            if (i > 0) _nextSlot(10, 240);
            schedule.witness();
        }
    }

    /// @dev Witnesses `MISSES` slots in a row from the next one and moves into the slot after them,
    /// where, with no head since, a promotion is due.
    function _lapse() internal {
        _nextSlot(10, 240);
        _witnessFromNow(MISSES);
        _nextSlot(5, 240);
    }

    /// @dev Has each of `members`' standby keys hold `KEPT_VOUCHES` vouches of four epochs of its own, with the first,
    /// second and fourth struck in the store's own storage. Member `i` takes epochs `100 + 4i` to `103 + 4i`. The fourth
    /// epoch's vouch takes the place of the lowest epoch that the key held before, so the fourth epoch's field comes
    /// first. The third epoch, which no strike marks, comes last. Each exclusion check therefore reads every field and
    /// the store's real flags, cold for every key, and no other check of a strike reads these epochs.
    function _keepEveryVouch(address[] memory members) internal {
        for (uint256 i = 0; i < members.length; ++i) {
            (address key,,,,) = schedule.standbyOf(members[i]);
            if (key == address(0) || schedule.promotable(members[i]) != key) continue;
            uint64 first = uint64(100 + 4 * i);
            for (uint64 epoch = first; epoch < first + 4; ++epoch) {
                vm.mockCall(address(vault), abi.encodeWithSignature("signerEpoch()"), abi.encode(epoch));
                uint64 expiry = uint64(block.timestamp + 1 days);
                Vouch memory vouch =
                    _vouch(_signerKey(), members[i], key, registry.candidateOf(members[i]).release, 2, expiry);
                schedule.standbyCheck().addVouch(members[i], 2, expiry, vouch.signature, vouch.pqSignature);
            }
            vm.clearMockedCalls();
            (, uint64[] memory epochs) = schedule.standbyCheck().vouchesOf(key);
            assertEq(epochs.length, 4, "every key holds four vouches");
            assertEq(epochs[0], first + 3, "the fourth epoch's vouch in the lowest's place, read first");
            uint64[3] memory struck = [first, first + 1, first + 3];
            for (uint256 j; j < 3; ++j) {
                struckSlots.target(address(vault.checkpointStore()))
                    .sig("epochStruck(uint64)")
                    .with_key(uint256(struck[j]))
                    .checked_write(true);
            }
        }
    }

    /// @dev The private key of the vault's current signer.
    function _signerKey() internal view returns (uint256) {
        return privateKeyOf[vault.checkpointSigner()];
    }

    /// @dev A live head one seq past the epoch's held head, binding the turn in effect's current
    /// assignment and its member's release, stamped and signed now.
    function _nextHead() internal view returns (LogHeads.HeadV2 memory head) {
        uint64 epoch = vault.signerEpoch();
        (uint64 heldSeq, bytes32 heldLink, uint64 heldSignedAt,,) = logHeads.heads(epoch);
        (uint64 inEffect, OperatorSchedule.Turn memory current) = schedule.turnAt(uint64(block.timestamp));
        uint64 nowMs = uint64(block.timestamp) * 1000;
        head.seq = heldSeq + 1;
        head.link = keccak256(abi.encode("link", epoch, heldSeq + 1));
        (head.parentSeq, head.parentLink) = (heldSeq, heldLink);
        (head.turn, head.position, head.generation) = (inEffect, current.position, current.generation);
        head.release = registry.candidateOf(current.candidate).release;
        head.stamp = nowMs;
        head.signedAt = nowMs > heldSignedAt ? nowMs : heldSignedAt + 1;
        head.confirmer = confirmer;
    }

    /// @dev `head` as a held head under `hold`, binding Arbitrum block `blockNumber` and its hash.
    function _held(LogHeads.HeadV2 memory head, uint8 hold, uint64 blockNumber)
        internal
        pure
        returns (LogHeads.HeadV2 memory)
    {
        (head.hold, head.blockNumber, head.blockHash) = (hold, blockNumber, ARB.hashOf(blockNumber));
        return head;
    }

    /// @dev The `engine.log-head.v2` digest for the vault's current epoch, built by hand as the node
    /// builds it.
    function _digestV2(LogHeads.HeadV2 memory head) internal view returns (bytes32) {
        return _digestAt(head, vault.signerEpoch());
    }

    /// @dev The `engine.log-head.v2` digest for the vault's signer epoch `epoch`.
    function _digestAt(LogHeads.HeadV2 memory head, uint64 epoch) internal view returns (bytes32) {
        return keccak256(
            bytes.concat(
                abi.encodePacked(
                    "engine.log-head.v2",
                    uint64(block.chainid),
                    address(vault),
                    epoch,
                    head.seq,
                    head.link,
                    head.parentSeq,
                    head.parentLink,
                    head.turn
                ),
                abi.encodePacked(
                    head.position,
                    head.release,
                    head.generation,
                    head.stamp,
                    head.signedAt,
                    head.hold,
                    head.confirmer,
                    head.blockNumber,
                    head.blockHash
                )
            )
        );
    }

    /// @dev `key`'s ECDSA half for `head` posted with `UNCHECKED_PQ`, as the suites that keep the vault's accepting
    /// verifier post it.
    function _sign(LogHeads.HeadV2 memory head, uint256 key) internal view returns (bytes memory) {
        return _signWith(head, key, UNCHECKED_PQ);
    }

    /// @dev `key`'s ECDSA half for `head` posted with the ML-DSA half `pq`: over the head's digest bound to `pq`.
    function _signWith(LogHeads.HeadV2 memory head, uint256 key, bytes memory pq) internal view returns (bytes memory) {
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(key, hybridHeadDigest(_digestV2(head), keccak256(pq)));
        return abi.encodePacked(r, s, v);
    }

    /// @dev `head`'s ML-DSA-65 half under the vault's current epoch's PQ key, as `EncodingPqVerifier` takes it.
    function _pqSign(LogHeads.HeadV2 memory head) internal view returns (bytes memory) {
        return _pqSignAt(head, vault.signerEpoch());
    }

    /// @dev `head`'s ML-DSA-65 half under signer epoch `epoch`'s PQ key, over its digest under that epoch.
    function _pqSignAt(LogHeads.HeadV2 memory head, uint64 epoch) internal view returns (bytes memory) {
        return pqSign(vault.signerPqAtEpoch(epoch), _digestAt(head, epoch));
    }

    /// @dev Asserts that `head` is the vault's current signer epoch's verified head.
    function _assertVerified(LogHeads.HeadV2 memory head) internal view {
        (uint64 seq, bytes32 link, uint64 signedAt,,) = logHeads.verifiedHeads(vault.signerEpoch());
        assertEq(seq, head.seq, "the verified head's seq");
        assertEq(link, head.link, "the verified head's link");
        assertEq(signedAt, head.signedAt, "the verified head's signing time");
    }

    /// @dev Points the vault at `EncodingPqVerifier`, which refuses every ML-DSA half but `pqSign`'s, as the timelock
    /// would, without its delay, so the turn in effect stays.
    function _checkPq() internal {
        _setPqVerifier(encodingPqVerifier());
    }

    /// @dev Points the vault at `verifier` as the timelock would, without its delay.
    function _setPqVerifier(PqVerifier verifier) internal {
        vm.prank(address(governance));
        vault.setPqVerifier(verifier);
    }

    /// @dev Posts `head` signed by the vault's current signer's pair.
    function _post(LogHeads.HeadV2 memory head) internal {
        bytes memory pq = _pqSign(head);
        logHeads.postV2(head, _signWith(head, _signerKey(), pq), pq);
    }

    /// @dev Posts the next live head.
    function _beat() internal returns (LogHeads.HeadV2 memory head) {
        head = _nextHead();
        _post(head);
    }

    /// @dev The epoch's held head.
    function _heldHead() internal view returns (LogHeads.Head memory head) {
        (head.seq, head.link, head.signedAt, head.boundBlock, head.postedAt) = logHeads.heads(vault.signerEpoch());
    }
}
