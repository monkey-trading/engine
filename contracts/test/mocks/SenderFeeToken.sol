// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ERC20} from "@openzeppelin-contracts/token/ERC20/ERC20.sol";

/// @notice A 6-decimal token that burns 1% of every transfer from its sender on top of the amount sent, to check the
/// bond escrow pays out only transfers that take exactly what it owes.
contract SenderFeeToken is ERC20 {
    constructor() ERC20("Sender Fee Token", "SFEE") {}

    function decimals() public pure override returns (uint8) {
        return 6;
    }

    function mint(address to, uint256 amount) external {
        _mint(to, amount);
    }

    function _update(address from, address to, uint256 value) internal override {
        if (from == address(0) || to == address(0)) return super._update(from, to, value);
        super._update(from, address(0), value / 100);
        super._update(from, to, value);
    }
}
