// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";
import {SubAccountFactory} from "../src/SubAccountFactory.sol";

/// The runtime code hashes in `test/fixtures/sub_account_code.json`, which a node's `[custody.sub_accounts]` pins
/// and checks against the chain before it records the factory, and which `scripts/release-files.py` holds every
/// release configuration to: a change to either contract changes its code, so it fails here until the fixture,
/// and with it every configuration that pins it, names the new code.
contract SubAccountCodeTest is Test {
    function testTheFixturePinsTheCodeTheFactoryAndItsImplementationRun() public {
        string memory fixture = vm.readFile(string.concat(vm.projectRoot(), "/test/fixtures/sub_account_code.json"));
        SubAccountFactory factory = new SubAccountFactory();
        assertEq(keccak256(address(factory).code), vm.parseJsonBytes32(fixture, ".factory_code_hash"));
        assertEq(keccak256(factory.implementation().code), vm.parseJsonBytes32(fixture, ".implementation_code_hash"));
    }
}
