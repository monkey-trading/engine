// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

/// @title IReleasePrograms
/// @notice The program hash of each release's replay dispute guest, by the vault's name for the release: the SP1
/// program that proves a micro-step of the commands that release's checkpoints cover. Zero for a release none is
/// recorded for.
interface IReleasePrograms {
    function programOf(bytes32 release) external view returns (bytes32);
}
