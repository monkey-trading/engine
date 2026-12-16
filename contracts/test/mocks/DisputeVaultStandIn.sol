// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {PqVerifier} from "../../src/PqVerifier.sol";

/// @notice A stand-in for a vault that names dispute contracts, which no vault yet does: the registry can follow
/// it (`setCustody` reads its signer), and `Staking` asks it `isDisputeContract`. Its deployer names the dispute
/// contracts and retires its signer. Tests and the dev scenarios only.
contract DisputeVaultStandIn {
    address public immutable deployer;
    /// @notice The ML-DSA-65 verifier a registry following it checks registrations through.
    PqVerifier public immutable pqVerifier;
    address public checkpointSigner;
    mapping(address account => bool named) public isDisputeContract;

    constructor(address signer, PqVerifier pqVerifier_) {
        deployer = msg.sender;
        checkpointSigner = signer;
        pqVerifier = pqVerifier_;
    }

    function name(address account, bool named) external {
        require(msg.sender == deployer, "deployer only");
        isDisputeContract[account] = named;
    }

    /// @dev Retires the signer, as the guardian does, so the registry may move to another vault.
    function retire() external {
        require(msg.sender == deployer, "deployer only");
        checkpointSigner = address(0);
    }

    function lastCheckpointAt() external view returns (uint64) {
        return uint64(block.timestamp);
    }

    function signerEpoch() external pure returns (uint64) {
        return 1;
    }
}
