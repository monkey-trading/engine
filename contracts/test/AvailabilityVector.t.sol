// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "../src/Availability.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {AvailabilityTest} from "./helpers/AvailabilityTest.sol";
import {nextCheckpoint, signCheckpoint} from "./helpers/CheckpointSigning.sol";
import {RangeBuilder} from "./helpers/RangeBuilder.sol";

/// `test/fixtures/availability-range.json`, which `engine-node`'s `availability::range` tests write and check: command
/// entries as the trading server's command digest hashes them, one larger than two 64 KiB chunks and one sealed in the v1
/// format, with a checkpoint's points over them. Each of its ranges publishes through `Availability` and stands, so the
/// contract rehashes the node's own bytes to the node's own prefixes.
contract AvailabilityVectorTest is AvailabilityTest {
    bytes[] internal vectorEntries;
    bool[] internal chunked;
    Availability.Point[] internal vectorPoints;

    function setUp() public override {
        super.setUp();
        string memory json = vm.readFile("test/fixtures/availability-range.json");
        for (uint256 i; vm.keyExistsJson(json, _at(".entries", i)); ++i) {
            string memory at = _at(".entries", i);
            vectorEntries.push(vm.parseJsonBytes(json, string.concat(at, ".bytes")));
            chunked.push(vm.parseJsonBool(json, string.concat(at, ".chunked")));
        }
        for (uint256 i; vm.keyExistsJson(json, _at(".points", i)); ++i) {
            string memory at = _at(".points", i);
            vectorPoints.push(
                Availability.Point(
                    uint64(vm.parseJsonUint(json, string.concat(at, ".seq"))),
                    vm.parseJsonBytes32(json, string.concat(at, ".prefix"))
                )
            );
        }
        assertEq(RangeBuilder.root(vectorPoints), vm.parseJsonBytes32(json, ".pointsRoot"), "the node's points root");
        CheckpointStore.Checkpoint memory c =
            nextCheckpoint(vault, vectorPoints[vectorPoints.length - 1].seq, keccak256("vector root"));
        (c.prefix, c.points) = (vm.parseJsonBytes32(json, ".prefix"), RangeBuilder.root(vectorPoints));
        store.postCheckpoint(c, signCheckpoint(address(vault), c, KEY), "");
    }

    function test_eachRangeOfTheNodesVectorPublishesAndStands() public {
        assertTrue(vectorEntries[7].length > 2 * RangeBuilder.CHUNK, "an entry larger than two chunks");
        assertFalse(chunked[12], "an entry hashed whole");
        uint64 seq = vectorPoints[vectorPoints.length - 1].seq;
        for (uint32 index; index + 1 < vectorPoints.length; ++index) {
            uint256 id = _challenge(seq, index);
            availability.bound(id, RangeBuilder.bounds(vectorPoints, index));
            Availability.Challenge memory c = availability.challengeOf(id);
            bytes memory pieces;
            for (uint64 s = c.firstSeq; s <= c.endSeq; ++s) {
                pieces = bytes.concat(pieces, _pieces(s));
            }
            vm.prank(publisher);
            availability.publish(id, pieces);
            assertEq(
                uint8(availability.challengeOf(id).status), uint8(Availability.Status.Published), "the range stands"
            );
        }
    }

    /// @dev The JSON path of element `i` of the array at `path`.
    function _at(string memory path, uint256 i) internal pure returns (string memory) {
        return string.concat(path, "[", vm.toString(i), "]");
    }

    /// @dev The pieces of the vector's entry at `seq`: whole for a v1 entry, its chunks for a v2 one.
    function _pieces(uint64 seq) internal view returns (bytes memory) {
        if (!chunked[seq]) return RangeBuilder.piece(0x03, vectorEntries[seq]);
        bytes[] memory one = new bytes[](1);
        one[0] = vectorEntries[seq];
        return RangeBuilder.pieces(one);
    }
}
