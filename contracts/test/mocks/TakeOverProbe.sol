// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "../../src/Availability.sol";
import {BondEscrow} from "../../src/BondEscrow.sol";
import {ReplayDisputeTakeOver} from "../../src/ReplayDisputeTakeOver.sol";
import {Vault} from "../../src/Vault.sol";

/// A take-over extension with one more call, which reports the caller and the address that it runs at. A game built over
/// it shows what a call that reaches the take-over extension through both delegations sees.
contract TakeOverProbe is ReplayDisputeTakeOver {
    constructor(
        Vault vault_,
        BondEscrow escrow_,
        Availability availability_,
        bytes32 genesisRoot_,
        uint64[3] memory times,
        uint64 maxListWeight_
    ) ReplayDisputeTakeOver(vault_, escrow_, availability_, genesisRoot_, times, maxListWeight_) {}

    /// @notice Returns `msg.sender` and `address(this)` as this call sees them.
    function probe() external view returns (address sender, address runsAt) {
        return (msg.sender, address(this));
    }
}
