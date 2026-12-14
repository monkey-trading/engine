// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

/// @notice A minter as deployed before `MonkeyMinter` capped mints at the emissions released: it answers `monkey()`,
/// a token with a cap, and has no `emissionsStart()`, so a trading server reading it is refused. It creates no token
/// itself, so forge leaves its bytecode deployable outside a test.
contract LegacyMinterStandIn {
    address public immutable monkey;

    constructor(address monkey_) {
        monkey = monkey_;
    }
}
