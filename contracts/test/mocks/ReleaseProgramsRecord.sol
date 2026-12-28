// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IReleasePrograms} from "../../src/IReleasePrograms.sol";

/// @notice A release record for the verifier's tests and its development scenario: anyone records a release's
///         program, which the registry's own record leaves to its timelock.
contract ReleaseProgramsRecord is IReleasePrograms {
    mapping(bytes32 release => bytes32 program) public programOf;

    function record(bytes32 release, bytes32 program) external {
        programOf[release] = program;
    }
}
