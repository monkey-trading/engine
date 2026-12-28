// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";

import {StepStatement} from "../src/IStepVerifier.sol";

/// @notice The contracts' `StepStatement` against the vector engine-core's test holds the guest's encoding to
///         (`test/fixtures/step-statement.json`): every field of the 18 words decodes to the value the vector names.
contract StepStatementTest is Test {
    function test_theStatementDecodesTheGuestsEncodingFieldByField() public view {
        string memory json = vm.readFile("test/fixtures/step-statement.json");
        bytes memory encoded = vm.parseJsonBytes(json, ".encoded");
        assertEq(encoded.length, 18 * 32);
        StepStatement memory s = abi.decode(encoded, (StepStatement));
        assertEq(s.chainId, vm.parseJsonUint(json, ".chainId"));
        assertEq(s.vault, vm.parseJsonAddress(json, ".vault"));
        assertEq(s.game, vm.parseJsonAddress(json, ".game"));
        assertEq(s.release, vm.parseJsonBytes32(json, ".release"));
        assertEq(s.step, vm.parseJsonUint(json, ".step"));
        assertEq(s.inputRoot, vm.parseJsonBytes32(json, ".inputRoot"));
        assertEq(s.inputLength, vm.parseJsonUint(json, ".inputLength"));
        assertEq(s.inputSeal, vm.parseJsonBytes32(json, ".inputSeal"));
        assertEq(s.preRoot, vm.parseJsonBytes32(json, ".preRoot"));
        assertEq(s.preContinuation, vm.parseJsonBytes32(json, ".preContinuation"));
        assertEq(s.postRoot, vm.parseJsonBytes32(json, ".postRoot"));
        assertEq(s.postContinuation, vm.parseJsonBytes32(json, ".postContinuation"));
        assertEq(s.firstList, vm.parseJsonBytes32(json, ".firstList"));
        assertEq(s.secondList, vm.parseJsonBytes32(json, ".secondList"));
        assertEq(s.firstWeight, vm.parseJsonUint(json, ".firstWeight"));
        assertEq(s.secondWeight, vm.parseJsonUint(json, ".secondWeight"));
        assertEq(s.postHalt, vm.parseJsonBytes32(json, ".postHalt"));
        assertEq(s.malformed, vm.parseJsonBool(json, ".malformed"));
        assertEq(abi.encode(s), encoded, "and encodes back to the same bytes");
    }
}
