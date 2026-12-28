// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {InputRecords} from "./InputRecords.sol";

/// @title DepositInputs
/// @notice The count, running hash and emission times of the vault's deposit events (`InputRecords`): the vault
/// that deploys it records each deposit here in the call that emits its event, so the n-th record is deposit id
/// n - 1. A record is the event the vault emitted, encoded as `InputRecords` defines: `Deposited(id, account, from,
/// amount)` for a trader's deposit, `HouseDeposited(id, from, amount)` for the house's and `SurplusBooked(id,
/// amount)` for a booked surplus. A checkpoint commits the count and hash of the deposits its state consumed through
/// the finalised frontier, and `InputProof` holds them to this storage.
/// @dev Kept apart from the vault so the vault stays within EIP-170. The vault creates it in its constructor, at its
/// CREATE nonce 3, after its checkpoint store. There is no admin and no upgrade.
contract DepositInputs is InputRecords {
    bytes32 private constant DEPOSITED = keccak256("Deposited(uint256,address,address,uint256)");
    bytes32 private constant HOUSE_DEPOSITED = keccak256("HouseDeposited(uint256,address,uint256)");
    bytes32 private constant SURPLUS_BOOKED = keccak256("SurplusBooked(uint256,uint256)");

    /// @notice The vault that created this contract, the only caller of `record`.
    address public immutable vault;

    /// @notice A caller other than the vault.
    error NotVault();

    constructor() {
        vault = msg.sender;
    }

    /// @notice Records deposit `id`, `amount` USDC base units from `from`: a trader's to `account`, the house's when
    /// `account` is zero, or a booked surplus when `from` is zero too.
    /// @dev Reverts `NotVault` for any other caller. The vault assigns ids in order and records each once, so the
    /// count is always the vault's deposit count.
    function record(uint256 id, address account, address from, uint256 amount) external {
        if (msg.sender != vault) revert NotVault();
        if (account != address(0)) {
            _recordInput(DEPOSITED, abi.encode(id, account, from, amount));
        } else if (from != address(0)) {
            _recordInput(HOUSE_DEPOSITED, abi.encode(id, from, amount));
        } else {
            _recordInput(SURPLUS_BOOKED, abi.encode(id, amount));
        }
    }
}
