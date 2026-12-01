// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {SubAccount} from "../src/SubAccount.sol";
import {SubAccountFactory} from "../src/SubAccountFactory.sol";
import {SubAccountDerivation} from "./helpers/SubAccountDerivation.sol";

/// The sub-account derivation vectors the engine checks too, in
/// `crates/core/tests/fixtures/sub_accounts.json`, computed with `cast` apart from either side.
contract SubAccountVectorsTest is SubAccountDerivation {
    string private fixture;
    SubAccountFactory private template;

    function setUp() public {
        fixture = vm.readFile(string.concat(vm.projectRoot(), "/../crates/core/tests/fixtures/sub_accounts.json"));
        template = new SubAccountFactory();
    }

    function testEveryCloneInitCodeHashIsTheMinimalCloneOfItsImplementation() public view {
        uint256 count = _count(".clones");
        assertGe(count, 3);
        for (uint256 i; i < count; ++i) {
            string memory entry = string.concat(".clones[", vm.toString(i), "]");
            address implementation = vm.parseJsonAddress(fixture, string.concat(entry, ".implementation"));
            bytes32 initCodeHash = vm.parseJsonBytes32(fixture, string.concat(entry, ".init_code_hash"));
            assertEq(keccak256(_cloneInitCode(implementation)), initCodeHash, entry);
        }
    }

    function testEveryAddressIsTheDerivationOfItsOwnerAndIndex() public view {
        uint256 count = _count(".addresses");
        assertGe(count, 8);
        for (uint256 i; i < count; ++i) {
            string memory entry = string.concat(".addresses[", vm.toString(i), "]");
            (address factory, bytes32 initCodeHash, address owner, uint256 index, bytes32 salt, address account) =
                _address(entry);
            assertEq(_salt(owner, index), salt, entry);
            assertEq(_create2(factory, salt, initCodeHash), account, entry);
            assertEq(vm.computeCreate2Address(salt, initCodeHash, factory), account, entry);
        }
    }

    /// The factory's own code, placed at each vector's factory address, derives and deploys the same
    /// account, since its runtime code does not depend on where it runs.
    function testTheFactoryAtEachVectorsAddressDeploysItsAccount() public {
        uint256 count = _count(".addresses");
        for (uint256 i; i < count; ++i) {
            string memory entry = string.concat(".addresses[", vm.toString(i), "]");
            (address factoryAt, bytes32 initCodeHash, address owner, uint256 index,, address account) = _address(entry);
            SubAccountFactory factory = SubAccountFactory(factoryAt);
            vm.etch(factoryAt, address(template).code);
            vm.etch(factory.implementation(), template.implementation().code);

            assertEq(factory.cloneInitCodeHash(), initCodeHash, entry);
            assertEq(factory.subAccountAddress(owner, index), account, entry);
            assertEq(factory.deploy(owner, index), account, entry);
            assertEq(SubAccount(account).owner(), owner, entry);
        }
    }

    function _address(string memory entry)
        private
        view
        returns (address factory, bytes32 initCodeHash, address owner, uint256 index, bytes32 salt, address account)
    {
        factory = vm.parseJsonAddress(fixture, string.concat(entry, ".factory"));
        initCodeHash = vm.parseJsonBytes32(fixture, string.concat(entry, ".init_code_hash"));
        owner = vm.parseJsonAddress(fixture, string.concat(entry, ".owner"));
        index = vm.parseJsonUint(fixture, string.concat(entry, ".index"));
        salt = vm.parseJsonBytes32(fixture, string.concat(entry, ".salt"));
        account = vm.parseJsonAddress(fixture, string.concat(entry, ".address"));
    }

    function _count(string memory key) private view returns (uint256 count) {
        while (vm.keyExistsJson(fixture, string.concat(key, "[", vm.toString(count), "]"))) ++count;
    }
}
