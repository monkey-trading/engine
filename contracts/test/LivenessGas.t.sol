// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {console} from "forge-std/Test.sol";

import {LogHeads} from "../src/LogHeads.sol";
import {OperatorSchedule} from "../src/OperatorSchedule.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";

/// Reports, before refunds and with cold storage as in their own transactions, a live and a held
/// heartbeat in steady state (the epoch already holding a head and the turn latched), each carrying an
/// ML-DSA-65 signature's 3,309 bytes that it stores the hash of, emits and does not verify, a witness of a
/// new slot after an earlier one, a promotion past one member of four, and a standby key
/// registration.
contract LivenessGasTest is LivenessTest {
    function setUp() public {
        _deployLiveness();
        _startTurn();
    }

    function _cool() internal {
        address check = address(schedule.standbyCheck());
        vm.cool(address(logHeads));
        vm.cool(address(schedule));
        vm.cool(check);
        vm.cool(address(registry));
        vm.cool(address(vault));
        vm.cool(address(ARB));
    }

    function test_GasOfAHeartbeatAWitnessAPromotionAndARegistration() public {
        _beat();
        vm.warp(block.timestamp + 30);
        LogHeads.HeadV2 memory live = _nextHead();
        // A real signature's bytes are uniformly distributed, so its calldata is priced as nonzero.
        bytes memory pq = new bytes(3309);
        for (uint256 i = 0; i < pq.length; ++i) {
            pq[i] = 0xab;
        }
        bytes memory liveSignature = _signWith(live, _signerKey(), pq);
        _cool();
        logHeads.postV2(live, liveSignature, pq);
        uint256 liveGas = vm.lastCallGas().gasTotalUsed;

        vm.warp(block.timestamp + 30);
        ARB.setBlockNumber(ARB.arbBlockNumber() + 120);
        LogHeads.HeadV2 memory held = _held(_nextHead(), 1, uint64(ARB.arbBlockNumber() - 1));
        bytes memory heldSignature = _signWith(held, _signerKey(), pq);
        _cool();
        logHeads.postV2(held, heldSignature, pq);
        uint256 heldGas = vm.lastCallGas().gasTotalUsed;

        _nextSlot(10, 240);
        schedule.witness();
        _nextSlot(10, 240);
        _cool();
        schedule.witness();
        uint256 witnessGas = vm.lastCallGas().gasTotalUsed;

        _nextSlot(10, 240);
        _witnessFromNow(MISSES - 2);
        _nextSlot(5, 240);
        _cool();
        schedule.promote();
        uint256 promoteGas = vm.lastCallGas().gasTotalUsed;

        address key = _freshStandbyKey();
        uint64 expiry = uint64(block.timestamp + 1 days);
        Vouch memory vouch = _vouch(_signerKey(), alice, key, registry.candidateOf(alice).release, 1, expiry);
        _cool();
        _sendStandby(alice, key, 1, expiry, vouch);
        uint256 registerGas = vm.lastCallGas().gasTotalUsed;

        console.log("live heartbeat, gas:", liveGas);
        console.log("held heartbeat, gas:", heldGas);
        console.log("witness, gas:", witnessGas);
        console.log("promotion, gas:", promoteGas);
        console.log("standby registration, gas:", registerGas);
        // `lastCallGas` meters a top-level call as a transaction: 21,000, its calldata at 16 gas a nonzero byte and 4 a
        // zero byte, and the call itself (`_pricedCalldata` checks it). The bounds take out the ML-DSA half's 3,309
        // bytes of calldata, 52,944 gas, and hold the rest: the 21,000, the head's other calldata, the ECDSA check,
        // the stored hash and digest, the half's bytes again in the event's data (about 27,800 gas), and the reads of
        // the epoch's PQ key, release and verified head.
        uint256 pqCalldata = _pricedCalldata(pq);
        assertLt(liveGas - pqCalldata, 160_000);
        assertLt(heldGas - pqCalldata, 170_000);
        assertLt(witnessGas, 95_000);
        // A promotion reads the vault's latest checkpoint, which the vault reads from its checkpoint store, asks the
        // schedule's clock when it is due, and records its assignment in the schedule's input records, two new words.
        assertLt(promoteGas, 650_000);
        // The registration under the stand-in verifier and key store: the record, the key's kept vouch, a new word in
        // the check, the key's voucher, a new word in the check's lineage, the check's eligibility reads, the stand-in's
        // stored key, the vouch's two halves and the ML-DSA-65 public key in the call and the event. The pinned verifier
        // adds about 1.6M gas for the ML-DSA-65 half, and the key store about 19.3M for a key's blob it does not hold yet.
        assertLt(registerGas, 260_000);
    }

    /// @dev `data`'s calldata gas, all nonzero bytes, once a probe shows `lastCallGas` meters it: a call carrying it
    /// costs 12 gas a byte more than one carrying as many zero bytes.
    function _pricedCalldata(bytes memory data) internal returns (uint256) {
        this.takeCalldata(new bytes(data.length));
        uint256 zeros = vm.lastCallGas().gasTotalUsed;
        this.takeCalldata(data);
        uint256 extra = vm.lastCallGas().gasTotalUsed - zeros;
        assertEq(extra, 12 * data.length, "lastCallGas prices calldata");
        return 16 * data.length;
    }

    event CalldataTaken(uint256 length);

    /// @dev Takes `data` in a call metered as a transaction, as a heartbeat's is (a view call is not): what
    /// `_pricedCalldata` measures.
    function takeCalldata(bytes calldata data) external {
        emit CalldataTaken(data.length);
    }

    /// A member's own moves to the release it holds add revisions to its assignment. `assignmentHeadOf`
    /// answers the same assignment, count and latest revision as reading every revision (`revisionOf`) does,
    /// at a cost that does not grow with them.
    function test_AnAssignmentsHeadReadsAtACostThatDoesNotGrowWithItsRevisions() public {
        _beat();
        uint16 position = schedule.turnOf(turn).position;
        uint256[2] memory counts = [uint256(20), 220];
        uint256[2] memory headCosts;
        uint256 made = 0;
        for (uint256 k = 0; k < 2; ++k) {
            for (; made < counts[k]; ++made) {
                _moveRelease(alice, 200, made);
            }
            (OperatorSchedule.Assignment memory assignment, OperatorSchedule.Revision[] memory list) =
                _assignmentOf(turn, position);
            vm.cool(address(schedule));
            (OperatorSchedule.Assignment memory read, uint256 count, OperatorSchedule.Revision memory latest) =
                schedule.assignmentHeadOf(turn, position);
            headCosts[k] = vm.lastCallGas().gasTotalUsed;
            assertEq(abi.encode(read), abi.encode(assignment), "the same assignment");
            assertEq(count, list.length, "every revision counted");
            assertGt(count, counts[k], "the moves added revisions");
            assertEq(abi.encode(latest), abi.encode(list[count - 1]), "the latest revision");
        }
        assertEq(headCosts[1], headCosts[0], "the head's cost does not grow");
    }
}
