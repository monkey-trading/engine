// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

// The most bytes of runtime code a contract may deploy, EIP-170's limit, which Arbitrum enforces.
uint256 constant MAX_RUNTIME = 24_576;
// The most bytes of initcode a deployment may carry, its constructor's arguments included: EIP-3860's limit.
uint256 constant MAX_INITCODE = 49_152;
