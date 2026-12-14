// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Staking} from "../../src/Staking.sol";

/// @notice A test dispute contract: its deployer reserves, releases and slashes stake through it, as a dispute
/// contract's own rules would. Tests and the dev scenarios only.
contract TestDispute {
    address public immutable deployer;
    Staking public immutable staking;

    constructor(Staking staking_) {
        deployer = msg.sender;
        staking = staking_;
    }

    modifier onlyDeployer() {
        require(msg.sender == deployer, "deployer only");
        _;
    }

    function reserve(address account, uint256 amount) external onlyDeployer returns (uint256) {
        return staking.reserve(account, amount);
    }

    function release(address account, uint256 amount) external onlyDeployer {
        staking.release(account, amount);
    }

    function slash(address account, uint256 amount, address recipient) external onlyDeployer {
        staking.slash(account, amount, recipient);
    }

    function slashBond(address member, uint256 amount, address recipient) external onlyDeployer returns (uint256) {
        return staking.slashBond(member, amount, recipient);
    }
}
