//! The vault's historical `Deposited` event, which cannot authenticate a trader's funding address.

use alloy::sol;

sol! {
    event Deposited(uint256 indexed id, address indexed account, uint256 amount);
}
