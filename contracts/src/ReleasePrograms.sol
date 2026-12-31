// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IReleasePrograms} from "./IReleasePrograms.sol";

/// @title ReleasePrograms
/// @notice The program hash of each release's replay dispute guest: the SP1 program that proves a micro-step of the
/// commands a checkpoint of that release covers. The dispute game selects the guest by the release the vault named
/// current when a checkpoint was posted (`CheckpointStore.postedRelease`), so a checkpoint posted before a same-signer
/// upgrade proves under its own release's guest and a later one under the new release's. The registry deploys it in
/// its constructor, apart from the registry so the registry stays within EIP-170; the registry's timelock records a
/// release's program once, in the batch that approves, installs or names the release, from the hash the release's
/// manifest pins (`release.toml`'s `[guest] program`).
/// @dev Not upgradeable. A recorded program never changes, so every checkpoint a release made proves under the same
/// guest; a program recorded in error is answered by a new release, under a new config hash.
contract ReleasePrograms is IReleasePrograms {
    /// @notice The timelock that records programs: the registry's.
    address public immutable governance;

    /// @notice Each release's program hash, by the vault's name for the release (`keccak256` of its 48-byte launch
    /// measurement and its config's SHA-256); zero for a release none is recorded for.
    mapping(bytes32 release => bytes32 program) public programOf;

    event ReleaseProgramRecorded(bytes32 indexed release, bytes32 program, bytes launchDigest, bytes32 configHash);

    error ZeroAddress();
    error UnauthorizedGovernance();
    error InvalidLaunchDigest();
    error ZeroProgram();
    error ProgramRecorded(bytes32 program);

    constructor(address governance_) {
        if (governance_ == address(0)) revert ZeroAddress();
        governance = governance_;
    }

    /// @notice Records `program` as the guest of the release with SEV-SNP launch measurement `launchDigest`, running
    /// the config whose SHA-256 is `configHash`. Only the timelock records, and a release's program never changes:
    /// reverts `ProgramRecorded` for a release that has another, and recording the one it has changes nothing, so
    /// every batch that names, approves or installs the release may carry the call.
    function recordProgram(bytes calldata launchDigest, bytes32 configHash, bytes32 program) external {
        if (msg.sender != governance) revert UnauthorizedGovernance();
        if (launchDigest.length != 48) revert InvalidLaunchDigest();
        if (program == 0) revert ZeroProgram();
        bytes32 release = keccak256(abi.encodePacked(launchDigest, configHash));
        bytes32 recorded = programOf[release];
        if (recorded == program) return;
        if (recorded != 0) revert ProgramRecorded(recorded);
        programOf[release] = program;
        emit ReleaseProgramRecorded(release, program, launchDigest, configHash);
    }
}
