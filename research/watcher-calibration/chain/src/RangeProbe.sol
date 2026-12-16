// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

/// @notice Measures what a published command range and a checkpoint's added fields cost on chain. `publish` extends
/// the command prefix over log entries as the trading server does (`crates/node/src/log/commitment.rs`): each
/// entry's identity is SHA-256 over `engine.log.command.v1` and the entry, the bytes of a serialized `CommandEntry`
/// without the log line's `"entry":"command"` envelope, and the prefix SHA-256 over
/// `engine.log.command-prefix.v1`, the previous prefix and that identity. `store` writes fresh storage slots, as
/// checkpoint v3's fields would.
contract RangeProbe {
    bytes32 public prefix;
    mapping(uint256 => bytes32) public slots;

    function publish(bytes32 start, bytes[] calldata entries) external returns (bytes32 p) {
        p = start;
        for (uint256 i; i < entries.length; ++i) {
            bytes32 identity = sha256(abi.encodePacked("engine.log.command.v1", entries[i]));
            p = sha256(abi.encodePacked("engine.log.command-prefix.v1", p, identity));
        }
        prefix = p;
    }

    function store(uint256 first, uint256 count) external {
        for (uint256 i; i < count; ++i) {
            slots[first + i] = bytes32(first + i + 1);
        }
    }
}
