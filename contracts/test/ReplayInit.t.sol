// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";

import {ReplayInit} from "../src/ReplayInit.sol";

/// INIT's continuation hash, held to the vectors `engine-core`'s own encoding writes
/// (`crates/core/tests/fixtures/replay_init.json`), with the empty engine's state root a game deploys with.
contract ReplayInitTest is Test {
    struct Vector {
        bytes32 hash;
        uint64 len;
        bytes32 root;
        bytes32 seal;
        uint64 seq;
        uint64 ts;
    }

    function test_initHashesAsTheEngineEncodesIt() public {
        string memory json = vm.readFile("../crates/core/tests/fixtures/replay_init.json");
        Vector[] memory vectors = abi.decode(vm.parseJson(json, ".vectors"), (Vector[]));
        assertGe(vectors.length, 4);
        ReplayInit init = new ReplayInit();
        for (uint256 i; i < vectors.length; ++i) {
            Vector memory v = vectors[i];
            assertEq(init.hash(v.seq, v.ts, v.root, v.len, v.seal), v.hash, vm.toString(v.seq));
        }
    }

    function test_theGenesisRootIsTheOneTheTestsDeployWith() public view {
        string memory json = vm.readFile("../crates/core/tests/fixtures/replay_init.json");
        assertEq(
            vm.parseJsonBytes32(json, ".genesis_root"),
            0x3015cc2d99d74b48829b4113878a737afc27da09f8f68c134672bd184b3ae31a
        );
    }
}
