// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Clones} from "@openzeppelin-contracts/proxy/Clones.sol";

import {SubAccount} from "./SubAccount.sol";

/// @title SubAccountFactory
/// @notice Deploys a trader's sub-account at the address the engine derives for it:
/// `CREATE2(factory, keccak256(abi.encode(owner, index)), cloneInitCodeHash())`, an EIP-1167 minimal
/// clone of `implementation()` that pays only `owner`. The vault pays that address whether or not
/// anything is deployed there yet; `deploy` puts the clone there afterwards, for anyone.
/// @dev Permissionless, with no immutables and no storage: the implementation's address follows from
/// this contract's own, so the runtime code is the same wherever it deploys.
contract SubAccountFactory {
    /// @dev The EIP-1167 clone's init code around the implementation's address.
    bytes20 private constant CLONE_PREFIX = hex"3d602d80600a3d3981f3363d3d373d3d3d363d73";
    bytes15 private constant CLONE_SUFFIX = hex"5af43d82803e903d91602b57fd5bf3";

    /// @notice `owner`'s sub-account `index` deployed at `account`.
    event SubAccountDeployed(address indexed owner, uint256 indexed index, address account);

    error ImplementationMisplaced(address deployed, address expected);
    error ZeroOwner();

    constructor() {
        address deployed = address(new SubAccount());
        if (deployed != implementation()) revert ImplementationMisplaced(deployed, implementation());
    }

    /// @notice The clones' implementation: the constructor's one deployment, at this contract's
    /// CREATE address for nonce 1, `keccak256(rlp([address(this), 1]))`.
    function implementation() public view returns (address) {
        return address(uint160(uint256(keccak256(abi.encodePacked(bytes2(0xd694), address(this), bytes1(0x01))))));
    }

    /// @notice The keccak256 of the init code every clone deploys with, as the engine derives it.
    function cloneInitCodeHash() external view returns (bytes32) {
        return keccak256(abi.encodePacked(CLONE_PREFIX, implementation(), CLONE_SUFFIX));
    }

    /// @notice The address of `owner`'s sub-account `index`, deployed or not.
    function subAccountAddress(address owner, uint256 index) external view returns (address) {
        return Clones.predictDeterministicAddress(implementation(), _salt(owner, index));
    }

    /// @notice Deploys `owner`'s sub-account `index` and returns its address. Anyone may call it; the
    /// sub-account always pays `owner`. Where it is already deployed, returns it and changes nothing,
    /// so a deploy someone else sent first leaves the same contract with the same owner.
    function deploy(address owner, uint256 index) external returns (address account) {
        if (owner == address(0)) revert ZeroOwner();
        bytes32 salt = _salt(owner, index);
        address target = implementation();
        account = Clones.predictDeterministicAddress(target, salt);
        // Only this contract can create code there, and it initialises in the same call.
        if (account.code.length != 0) return account;
        emit SubAccountDeployed(owner, index, account);
        Clones.cloneDeterministic(target, salt);
        SubAccount(account).initialize(owner);
    }

    function _salt(address owner, uint256 index) private pure returns (bytes32) {
        return keccak256(abi.encode(owner, index));
    }
}
