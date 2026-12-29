// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IReleasePrograms} from "../../src/IReleasePrograms.sol";

/// @notice A stand-in record of each release's guest program, for the tests and the development stack until the
/// registry's own is deployed: anyone records one.
contract ReleaseProgramsStandIn is IReleasePrograms {
    mapping(bytes32 release => bytes32 program) public programOf;

    function record(bytes32 release, bytes32 program) external {
        programOf[release] = program;
    }
}
