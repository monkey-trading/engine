// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {OperatorRegistry} from "./OperatorRegistry.sol";
import {PqCheck, PqVerifier} from "./PqVerifier.sol";

/// @dev The domain a standby vouch's digest hashes first (`standbyVouchDigest`).
bytes32 constant STANDBY_VOUCH_DOMAIN = keccak256("engine.standby-vouch.v2");

/// @notice What a vouch binds of a candidate's standby key pair: the candidate, the key's address, its ML-DSA-65
/// key's PQ key id, keccak256 of the 1,952-byte public key, and the code hashes of that key's blob halves as the
/// vault verifier's key store records them, the release the key is vouched for, and the vouch's nonce and expiry.
struct StandbyVouch {
    address candidate;
    address key;
    bytes32 pqKeyId;
    bytes32 codeHash0;
    bytes32 codeHash1;
    bytes32 release;
    uint64 nonce;
    uint64 expiry;
}

/// @notice The digest both halves of a vouching key pair sign, with no message prefix, for `vouch` on chain
/// `chainId`, bound to `vault`, `registry` and `schedule`: ECDSA signs it, and ML-DSA-65 signs
/// `engine.hybrid.v1 ‖ digest`. It names the standby key's PQ key id and blob code hashes, so neither half of a
/// vouch pairs the key's address with another ML-DSA-65 key.
function standbyVouchDigest(
    uint256 chainId,
    address vault,
    address registry,
    address schedule,
    StandbyVouch memory vouch
) pure returns (bytes32) {
    return keccak256(abi.encode(STANDBY_VOUCH_DOMAIN, chainId, vault, registry, schedule, vouch));
}

/// @dev What the check reads of the schedule that deployed it.
interface IStandbySchedule {
    function registry() external view returns (OperatorRegistry);
    function standbyHolder(address key) external view returns (address candidate);
    function promotable(address candidate) external view returns (address key);
    function standbyOf(address candidate)
        external
        view
        returns (address key, bytes32 pqKeyId, bytes32 release, uint64 at, uint64 vouchedUnder);
}

/// @dev What the check reads of the registry's vault: its signer pair and epoch, the signers it ever installed and its
/// ML-DSA-65 verifier.
interface IStandbyVault {
    function checkpointSigner() external view returns (address);
    function checkpointSignerPq() external view returns (bytes32);
    function signerEpoch() external view returns (uint64);
    function wasSigner(address signer) external view returns (bool);
    function pqVerifier() external view returns (PqVerifier);
}

/// @dev What the check reads and writes of the key store the vault's verifier reads (`src/pq/PqKeyStore.sol`).
interface IStandbyKeyStore {
    function deploy(bytes calldata pk) external returns (bytes32 keyId);
    function blobs(bytes32 keyId)
        external
        view
        returns (address half0, address half1, bytes32 codeHash0, bytes32 codeHash1);
}

/// @title StandbyCheck
/// @notice The schedule's check of a standby key pair's registration, apart from the schedule so the schedule stays
/// within EIP-170: the candidate's eligibility to register the key, and the key pair's vouch. A standby key is a
/// pair, its secp256k1 address and an ML-DSA-65 key, and both halves of a vouching pair, the vault's current signer
/// pair or a standby key pair the schedule lists as promotable, sign one digest (`standbyVouchDigest`) that names the
/// key's address, its ML-DSA-65 key's PQ key id and the code hashes of that key's blob halves. So no ECDSA vouch can
/// be paired with another ML-DSA-65 key, and the voucher, an enclave that rebuilt the blob from the attested key,
/// binds the blob the key store holds.
/// @notice The ECDSA half is checked first, then the ML-DSA-65 half through the vault's verifier, which the vault's
/// timelock alone repoints. Only then does the check store the key's blob in the key store that verifier reads
/// (`PqKeyStore.deploy`), so a promotion only installs the pair, and require the store's code hashes to be the
/// vouched ones: a refused vouch spends nothing on the expansion.
/// @notice A registration also names the signer epoch that vouched for the key, which the schedule keeps with it: the
/// vault's signer's epoch, or, for a key a standby key vouched for, the epoch that vouched for that key. The schedule
/// promotes no key whose epoch a strike struck (`CheckpointStore.epochStruck`), so a struck key's vouches, and the
/// vouches of the keys it vouched for, install no signer.
/// @dev The schedule deploys it and asks it alone. It keeps no state, and reads the schedule's registry, vault and
/// standby records back from the schedule that deployed it. Not upgradeable.
contract StandbyCheck {
    /// @notice The schedule that deployed this check, which the digest names.
    IStandbySchedule public immutable schedule;

    /// @notice The candidate is not registered with the registry.
    error NotRegistered();
    /// @notice The key is zero, was registered before, or was the vault's signer.
    error InvalidStandbyKey(address key);
    /// @notice The vouch expired.
    error VouchExpired(uint64 expiry);
    /// @notice The timelock has not approved the candidate's release for it.
    error ReleaseNotApproved(bytes32 release);
    /// @notice The vouch's ECDSA half recovers no one, or no key that may vouch: neither the vault's current signer
    /// nor a standby key the schedule lists as promotable.
    error InvalidVouch(address voucher);
    /// @notice The vouch's ML-DSA-65 half is not the voucher's ML-DSA-65 key's signature over the digest.
    error InvalidPqVouch(address voucher);
    /// @notice The key store records other code hashes for the key's blob than the vouch names.
    error BlobMismatch(bytes32 pqKeyId);

    constructor() {
        schedule = IStandbySchedule(msg.sender);
    }

    /// @notice The digest both halves of a vouching key pair sign for `vouch`, bound to this chain, the schedule's
    /// vault and registry, and the schedule (`standbyVouchDigest`).
    function vouchDigest(StandbyVouch memory vouch) public view returns (bytes32) {
        OperatorRegistry registry = schedule.registry();
        return standbyVouchDigest(block.chainid, address(registry.vault()), address(registry), address(schedule), vouch);
    }

    /// @notice Checks `vouch`'s candidate's registration of the pair of `vouch`'s key and `pqPublicKey`, a 1,952-byte
    /// ML-DSA-65 public key, whose blob halves the registration names the code hashes of in `vouch`, and returns the
    /// key's PQ key id, the candidate's release, the voucher and the signer epoch that vouched for the key: the
    /// voucher's own while it is the vault's signer, else the epoch that vouched for the voucher's key. The candidate
    /// is registered with the schedule's
    /// registry (`NotRegistered` otherwise), the key is not zero, was never registered and never the vault's signer
    /// (`InvalidStandbyKey`), the vouch's expiry has not passed (`VouchExpired`), and the timelock approved the
    /// candidate's release for it (`ReleaseNotApproved`). Both halves of a vouching pair sign the vouch digest naming
    /// the release and the key's PQ key id, which it fills into `vouch`, and the code hashes: `signature`, ECDSA,
    /// recovers the vault's current signer or a standby key the schedule lists as promotable (`InvalidVouch`
    /// otherwise), and `pqSignature`, ML-DSA-65, verifies under that signer epoch's or that standby key pair's
    /// ML-DSA-65 key (`InvalidPqVouch` otherwise). Then it stores the key's blob in the key store the vault's verifier
    /// reads, about 19.3M gas for a key not stored yet, whose code hashes must be the vouched ones (`BlobMismatch`). A
    /// key of another length reverts in the store.
    function check(
        StandbyVouch memory vouch,
        bytes calldata pqPublicKey,
        bytes calldata signature,
        bytes calldata pqSignature
    ) external returns (bytes32 pqKeyId, bytes32 release, address voucher, uint64 epoch) {
        IStandbyVault vault;
        (release, vault) = _eligible(vouch);
        pqKeyId = keccak256(pqPublicKey);
        (vouch.release, vouch.pqKeyId) = (release, pqKeyId);
        (voucher, epoch) = _voucher(vault, vouch, signature, pqSignature);
        _storeBlob(vault.pqVerifier(), pqPublicKey, vouch);
    }

    /// @dev The voucher whose pair signs `vouch`'s digest with both halves: `signature` recovers it, and `pqSignature`
    /// verifies under its ML-DSA-65 key through `vault`'s verifier (`check`).
    function _voucher(
        IStandbyVault vault,
        StandbyVouch memory vouch,
        bytes calldata signature,
        bytes calldata pqSignature
    ) private view returns (address voucher, uint64 epoch) {
        bytes32 digest = vouchDigest(vouch);
        (voucher,,) = ECDSA.tryRecover(digest, signature);
        bytes32 pqKeyId;
        (pqKeyId, epoch) = _voucherPq(vault, voucher);
        if (!PqCheck.accepts(vault.pqVerifier(), pqKeyId, digest, pqSignature)) revert InvalidPqVouch(voucher);
    }

    /// @dev Stores `pqPublicKey`'s blob in `verifier`'s key store, and reverts `BlobMismatch` unless the store records
    /// `vouch`'s code hashes for `vouch`'s PQ key id.
    function _storeBlob(PqVerifier verifier, bytes calldata pqPublicKey, StandbyVouch memory vouch) private {
        IStandbyKeyStore store = IStandbyKeyStore(address(verifier.keyStore()));
        store.deploy(pqPublicKey);
        (,, bytes32 codeHash0, bytes32 codeHash1) = store.blobs(vouch.pqKeyId);
        if (codeHash0 != vouch.codeHash0 || codeHash1 != vouch.codeHash1) revert BlobMismatch(vouch.pqKeyId);
    }

    /// @dev The release of `vouch`'s candidate, once it may register `vouch`'s key until `vouch`'s expiry (`check`), and
    /// the schedule's vault.
    function _eligible(StandbyVouch memory vouch) private view returns (bytes32 release, IStandbyVault vault) {
        OperatorRegistry registry = schedule.registry();
        vault = IStandbyVault(address(registry.vault()));
        OperatorRegistry.Candidate memory registered = registry.candidateOf(vouch.candidate);
        if (registered.adminKey == address(0)) revert NotRegistered();
        address key = vouch.key;
        if (key == address(0) || schedule.standbyHolder(key) != address(0) || vault.wasSigner(key)) {
            revert InvalidStandbyKey(key);
        }
        if (vouch.expiry < block.timestamp) revert VouchExpired(vouch.expiry);
        release = registered.release;
        if (!registry.releaseApproved(keccak256(abi.encode(vouch.candidate, release)))) {
            revert ReleaseNotApproved(release);
        }
    }

    /// @dev The PQ key id of `voucher`'s ML-DSA-65 key: the vault's current signer epoch's, or a promotable standby key
    /// pair's. Reverts `InvalidVouch` for any other voucher, zero, the address a malformed signature recovers,
    /// included.
    function _voucherPq(IStandbyVault vault, address voucher) private view returns (bytes32 pqKeyId, uint64 epoch) {
        if (voucher != address(0) && voucher == vault.checkpointSigner()) {
            return (vault.checkpointSignerPq(), vault.signerEpoch());
        }
        address holder = schedule.standbyHolder(voucher);
        if (voucher == address(0) || schedule.promotable(holder) != voucher) revert InvalidVouch(voucher);
        (, pqKeyId,,, epoch) = schedule.standbyOf(holder);
    }
}
