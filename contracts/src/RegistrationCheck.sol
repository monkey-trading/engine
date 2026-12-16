// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {PqCheck, PqVerifier} from "./PqVerifier.sol";

/// @dev What the check reads of the registry that deployed it.
interface IRegistrationRegistry {
    function vault() external view returns (address);
    function authorizationNonce(address adminKey) external view returns (uint256);
}

/// @dev What the check reads of the registry's vault: the ML-DSA-65 verifier its timelock points it at.
interface IPqVault {
    function pqVerifier() external view returns (PqVerifier);
}

/// @title RegistrationCheck
/// @notice The operator registry's check of an admin key's authorization of a candidate's registration, apart from
/// the registry so the registry stays within EIP-170. An admin key is a pair, its secp256k1 address and the PQ key
/// id of its ML-DSA-65 key, keccak256 of the 1,952-byte public key, and both halves sign one EIP-712 digest that
/// names the candidate, the address, the PQ key id and the key's next authorization nonce. So no ECDSA
/// authorization can be paired with another ML-DSA-65 key, and no key is registered for a candidate it did not
/// authorize.
/// @notice The ECDSA half is checked first. The ML-DSA-65 half is checked through the verifier the registry's vault
/// names (`Vault.pqVerifier`), which the vault's timelock alone repoints, so the registry holds no verifier of its
/// own. The verifier reads the key's expanded blob from its key store, so the key is deployed there
/// (`PqKeyStore.deploy`) before it signs a registration; a key the store does not hold is refused.
/// @dev The registry deploys it and asks it alone. It keeps no state, and reads the registry's vault and nonces
/// back from the registry that deployed it. Not upgradeable.
contract RegistrationCheck {
    /// @notice The EIP-712 type both halves of the admin key sign to authorize its registration by a candidate.
    bytes32 public constant REGISTRATION_AUTHORIZATION_TYPEHASH =
        keccak256("RegistrationAuthorization(address candidate,address adminKey,bytes32 adminPqKeyId,uint256 nonce)");

    /// @dev The EIP-712 domain registrations are signed under: the registry's, version 2, on this chain.
    bytes32 private constant DOMAIN_TYPEHASH =
        keccak256("EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)");

    /// @notice The registry that deployed this check, which the digest's domain names.
    IRegistrationRegistry public immutable registry;

    /// @notice The registry follows no vault yet, so no ML-DSA-65 verifier can be read.
    error VaultNotSet();

    constructor() {
        registry = IRegistrationRegistry(msg.sender);
    }

    /// @notice The EIP-712 digest both halves of the admin key `adminKey`, whose ML-DSA-65 key has PQ key id
    /// `adminPqKeyId`, sign to authorize `candidate`'s registration of the pair, over the key's next
    /// authorization nonce at the registry; the domain names the registry on this chain.
    function registrationDigest(address candidate, address adminKey, bytes32 adminPqKeyId)
        public
        view
        returns (bytes32)
    {
        bytes32 domain = keccak256(
            abi.encode(
                DOMAIN_TYPEHASH, keccak256("EngineOperatorRegistry"), keccak256("2"), block.chainid, address(registry)
            )
        );
        bytes32 structHash = keccak256(
            abi.encode(
                REGISTRATION_AUTHORIZATION_TYPEHASH,
                candidate,
                adminKey,
                adminPqKeyId,
                registry.authorizationNonce(adminKey)
            )
        );
        return keccak256(abi.encodePacked(hex"1901", domain, structHash));
    }

    /// @notice Whether `signature` and `pqSignature` are the admin key pair's authorization of `candidate`'s
    /// registration of it, under `registrationDigest`: ECDSA recovers `adminKey`, then the vault's ML-DSA-65
    /// verifier accepts `pqSignature` as key `adminPqKeyId`'s. A malformed ECDSA signature recovers no one, and
    /// anything but the verifier's one-word magic value is a refusal (`PqCheck.accepts`).
    /// Reverts `VaultNotSet` while the registry follows no vault.
    function authorized(
        address candidate,
        address adminKey,
        bytes32 adminPqKeyId,
        bytes calldata signature,
        bytes calldata pqSignature
    ) external view returns (bool) {
        bytes32 digest = registrationDigest(candidate, adminKey, adminPqKeyId);
        (address recovered,,) = ECDSA.tryRecover(digest, signature);
        if (recovered != adminKey) return false;
        address vault = registry.vault();
        if (vault == address(0)) revert VaultNotSet();
        return PqCheck.accepts(IPqVault(vault).pqVerifier(), adminPqKeyId, digest, pqSignature);
    }
}
