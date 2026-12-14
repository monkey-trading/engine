// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {TimelockController} from "@openzeppelin-contracts/governance/TimelockController.sol";

/// @notice A vault stand-in whose claim roots anyone sets, as a false root that survived every
/// check would prove: `MonkeyMinter` reads only a vault's timelock, signer and claim roots.
contract ClaimRootStandIn {
    TimelockController public immutable governance;
    /// @notice A live signer, so the minter takes this stand-in as its vault.
    address public constant checkpointSigner = address(1);
    mapping(uint64 seq => bytes32 root) public claimRoot;

    constructor(TimelockController governance_) {
        governance = governance_;
    }

    function setClaimRoot(uint64 seq, bytes32 root) external {
        claimRoot[seq] = root;
    }
}
