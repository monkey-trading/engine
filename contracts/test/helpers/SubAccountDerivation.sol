// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";

/// @notice The engine's derivation of a sub-account's address, written out apart from the contracts.
abstract contract SubAccountDerivation is Test {
    bytes internal constant CLONE_PREFIX = hex"3d602d80600a3d3981f3363d3d373d3d3d363d73";
    bytes internal constant CLONE_SUFFIX = hex"5af43d82803e903d91602b57fd5bf3";

    function _cloneInitCode(address implementation) internal pure returns (bytes memory) {
        return abi.encodePacked(CLONE_PREFIX, implementation, CLONE_SUFFIX);
    }

    function _salt(address owner, uint256 index) internal pure returns (bytes32) {
        return keccak256(abi.encode(owner, index));
    }

    /// The low 20 bytes of `keccak256(0xff ++ factory ++ salt ++ initCodeHash)`.
    function _create2(address factory, bytes32 salt, bytes32 initCodeHash) internal pure returns (address) {
        return address(uint160(uint256(keccak256(abi.encodePacked(bytes1(0xff), factory, salt, initCodeHash)))));
    }
}
