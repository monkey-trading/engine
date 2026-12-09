// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {InputRecords} from "../../src/InputRecords.sol";

/// @notice `InputRecords` recording whatever a test names, for the shared vectors.
contract InputRecordsHarness is InputRecords {
    function record(bytes32 kind, bytes calldata fields) external {
        _recordInput(kind, fields);
    }
}
