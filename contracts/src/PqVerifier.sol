// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

/// @notice The pinned ML-DSA-65 verifier's context-taking entry point (`src/pq/zknox/ZKNOX_dilithium65.sol`).
interface IMlDsa65Verifier {
    function verify(bytes calldata pk, bytes calldata m, bytes calldata signature, bytes calldata ctx)
        external
        view
        returns (bool);
}

/// @notice What `PqVerifier` reads from the key store (`src/pq/PqKeyStore.sol`).
interface IPqKeyStore {
    function halves(bytes32 keyId) external view returns (address half0, address half1);
}

/// @title PqVerifier
/// @notice The ML-DSA-65 half of the enclave's hybrid signatures: whether a signature is the signature of the
///         key `keyId` names over `engine.hybrid.v1 ‖ digest`, FIPS 204's pure variant with an empty context. A
///         caller checks the ECDSA half first, then requires this contract's magic value.
/// @notice It holds no state: the verifier and the key store are fixed at deployment, and a caller that needs
///         another verification relation is pointed at another `PqVerifier` by its timelock.
/// @dev A key's blob comes only from the key store, which holds the canonical expansion of each key it names,
///      never from the caller. The verifier reverts rather than refuses on a malformed signature or blob, and a
///      call to an address with no code succeeds with no data: each is a refusal here, as is running out of the
///      fixed gas the verifier is given.
contract PqVerifier {
    /// @notice What `verify` returns for a valid signature.
    bytes4 public constant MAGIC = PqVerifier.verify.selector;
    /// @notice What `verify` returns for any other.
    bytes4 public constant REFUSED = 0xffffffff;
    /// @notice The gas the verifier is given. The costliest valid input on the 48-byte message
    /// needs at least 1,591,569, as `snapshots/PqVerifier.json` records, so this leaves room above it.
    uint256 public constant VERIFY_GAS = 2_000_000;
    /// @dev The domain the ML-DSA half signs under, before the digest (`engine_wire::HYBRID_TAG`).
    bytes16 internal constant HYBRID_TAG = "engine.hybrid.v1";

    /// @notice The pinned ML-DSA-65 verifier.
    address public immutable verifier;
    /// @notice The store of expanded key blobs, by PQ key id.
    IPqKeyStore public immutable keyStore;

    error NoCode(address account);

    constructor(address verifier_, IPqKeyStore keyStore_) {
        if (verifier_.code.length == 0) revert NoCode(verifier_);
        if (address(keyStore_).code.length == 0) revert NoCode(address(keyStore_));
        verifier = verifier_;
        keyStore = keyStore_;
    }

    /// @notice `MAGIC` when `signature` is the ML-DSA-65 signature of key `keyId` over `engine.hybrid.v1 ‖
    ///         digest`, and `REFUSED` otherwise, a key the store does not hold included.
    function verify(bytes32 keyId, bytes32 digest, bytes calldata signature) external view returns (bytes4) {
        (address half0, address half1) = keyStore.halves(keyId);
        if (half0 == address(0)) return REFUSED;
        (bool ok, bytes memory result) = verifier.staticcall{gas: VERIFY_GAS}(
            abi.encodeCall(
                IMlDsa65Verifier.verify,
                (abi.encodePacked(half0, half1), abi.encodePacked(HYBRID_TAG, digest), signature, "")
            )
        );
        return ok && result.length == 32 && uint256(bytes32(result)) == 1 ? MAGIC : REFUSED;
    }
}

/// @title PqCheck
/// @notice A caller's side of `PqVerifier.verify`, for the contracts that check an ML-DSA-65 half after its ECDSA
///         half: the log heads and the fault proofs.
library PqCheck {
    /// @notice Whether `verifier` accepts `signature` as key `keyId`'s over `engine.hybrid.v1 ‖ digest`: a call that
    ///         succeeds and returns exactly one word, `PqVerifier.verify.selector` left-aligned. Anything else is a
    ///         refusal: a revert, an address with no code, which returns no data, and a call starved by the
    ///         caller's gas limit, since the call takes all the gas left and the only cap is the verifier's own.
    function accepts(PqVerifier verifier, bytes32 keyId, bytes32 digest, bytes calldata signature)
        internal
        view
        returns (bool)
    {
        (bool ok, bytes memory result) =
            address(verifier).staticcall(abi.encodeCall(PqVerifier.verify, (keyId, digest, signature)));
        return ok && result.length == 32 && bytes32(result) == bytes32(PqVerifier.verify.selector);
    }
}
