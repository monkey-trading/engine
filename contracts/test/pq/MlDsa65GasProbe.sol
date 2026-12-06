// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

/// @notice The ML-DSA-65 verifier's context-taking entry point.
interface IMlDsa65Verifier {
    function verify(bytes calldata pk, bytes calldata m, bytes calldata signature, bytes calldata ctx)
        external
        view
        returns (bool);
}

/// @title MlDsa65GasProbe
/// @notice Measures one verification as a caller pays for it: the gas between just before and just after
///         a `staticcall` to the verifier, the call's own cost included. Read through `eth_call`, so the
///         same code measures on any chain, with the verifier and key blobs put in place by state override
///         where they are not deployed.
contract MlDsa65GasProbe {
    /// @param cap the gas forwarded to the verifier, or 0 for all of it
    /// @return success whether the call returned rather than reverted
    /// @return valid whether it returned true
    /// @return gasUsed the gas the call took from the caller
    function measure(
        address verifier,
        bytes calldata pk,
        bytes calldata m,
        bytes calldata signature,
        bytes calldata ctx,
        uint256 cap
    ) external view returns (bool success, bool valid, uint256 gasUsed) {
        bytes memory data = abi.encodeCall(IMlDsa65Verifier.verify, (pk, m, signature, ctx));
        uint256 forwarded = cap == 0 ? gasleft() : cap;
        uint256 before = gasleft();
        bytes memory ret;
        (success, ret) = verifier.staticcall{gas: forwarded}(data);
        gasUsed = before - gasleft();
        valid = success && ret.length == 32 && abi.decode(ret, (bool));
    }
}
