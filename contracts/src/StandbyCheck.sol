// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {OperatorRegistry} from "./OperatorRegistry.sol";
import {PqCheck, PqVerifier} from "./PqVerifier.sol";
import {IStruckKeys, StandbyLineage} from "./StandbyLineage.sol";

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

/// @dev What the check reads of the registry's vault: its signer pair and epoch, the signers it ever installed, its
/// ML-DSA-65 verifier, its checkpoint store and its timelock.
interface IStandbyVault {
    function checkpointSigner() external view returns (address);
    function checkpointSignerPq() external view returns (bytes32);
    function signerEpoch() external view returns (uint64);
    function wasSigner(address signer) external view returns (bool);
    function pqVerifier() external view returns (PqVerifier);
    function checkpointStore() external view returns (IStandbyStore);
    function governance() external view returns (address);
}

/// @dev What the check reads of the vault's checkpoint store: the signer epochs a strike struck.
interface IStandbyStore {
    function epochStruck(uint64 epoch) external view returns (bool);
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
/// @notice The check stores the vouches that each standby key rests on, at most `KEPT_VOUCHES` of them (`vouchesOf`).
/// A vouch by the vault's signer stores that signer's epoch. A vouch by a promotable standby key stores the epochs that
/// key holds and no strike has marked. It does not pass on that key's root vouch. A key gains vouches at its
/// registration. It also gains a vouch by `addVouch`, which anyone may send with the vault's current signer's vouch for
/// a key the schedule lists as promotable. The vault's timelock may also give a key a root vouch (`rootVouch`). It is
/// stored as epoch 0, which no strike marks.
/// @notice The check records in its `lineage` the key that vouched for each registration, and the lineage stores it
/// permanently. A registration is rejected when its key would have more than `StandbyLineage.MAX_DEPTH` standby keys
/// in its vouch chain (`StandbyLineage.ChainTooDeep`). A vouch added later, by `addVouch` or `rootVouch`, changes no
/// key's chain. Only a registration lets a standby key vouch, so every vouch by a standby key is in a chain.
/// @notice The schedule promotes no key that was the vault's signer (`excluded`). Nor does it promote a key without a
/// root vouch whose every stored epoch a strike marked (`CheckpointStore.epochStruck`). A struck key's vouches, and the
/// vouches of the keys it vouched for, therefore install no signer unless another epoch or the timelock vouched for the
/// same key.
/// @notice The schedule also promotes no key whose vouch chain holds the signing key of a struck epoch
/// (`StandbyLineage.struck`). This holds whatever vouches the key holds, including a root vouch. Suppose that a standby
/// key vouches for registrations and later becomes the signing key of a struck epoch. The schedule then installs none
/// of the keys registered with its vouch, and none below them.
/// @dev The schedule deploys the check and asks it alone. The check stores each key's vouches, and reads the
/// schedule's registry, vault and standby records back from the schedule that deployed it. The check deploys its
/// lineage in its constructor. The check is not upgradeable.
contract StandbyCheck {
    /// @notice The most vouches the check stores for a standby key (`vouchesOf`). Four 64-bit fields fill one storage
    /// word, so an exclusion check reads one word for them all.
    uint256 public constant KEPT_VOUCHES = 4;
    /// @dev The field that stores a key's root vouch: epoch 0 plus one.
    uint64 private constant ROOT_FIELD = 1;

    /// @notice The schedule that deployed this check, which the digest names.
    IStandbySchedule public immutable schedule;
    /// @notice The vault that the schedule's log heads follow. Its strikes and signers decide whether a key is excluded,
    /// and its timelock gives root vouches.
    IStandbyVault public immutable vault;
    /// @dev The vault's checkpoint store, which records the struck epochs.
    IStandbyStore private immutable store;
    /// @notice The lineage that this check deployed. It stores the voucher of every key that this check registered.
    StandbyLineage public immutable lineage;

    /// @dev Each standby key's vouches, in `KEPT_VOUCHES` 64-bit fields of one word. An empty field is zero. Any other
    /// field is the vouch's signer epoch plus one, so the root vouch, epoch 0, is one.
    mapping(address key => uint256 fields) private kept;

    /// @notice `voucher` vouched for `candidate`'s standby key `key` (`addVouch`). The key now holds the epochs that the
    /// vouch rests on.
    event StandbyVouched(address indexed candidate, address indexed key, address voucher);
    /// @notice The vault's timelock gave standby key `key` a root vouch (`rootVouch`).
    event StandbyRootVouched(address indexed key);

    /// @notice The candidate is not registered with the registry.
    error NotRegistered();
    /// @notice The key is zero, was registered before, or was the vault's signer.
    error InvalidStandbyKey(address key);
    /// @notice The vouch expired.
    error VouchExpired(uint64 expiry);
    /// @notice The timelock has not approved the candidate's release for it.
    error ReleaseNotApproved(bytes32 release);
    /// @notice The vouch's ECDSA half recovers no one, or no key that may vouch. A registration's voucher must be the
    /// vault's current signer or a standby key the schedule lists as promotable. An added vouch's voucher must be the
    /// vault's current signer.
    error InvalidVouch(address voucher);
    /// @notice The vouch's ML-DSA-65 half is not the voucher's ML-DSA-65 key's signature over the digest.
    error InvalidPqVouch(address voucher);
    /// @notice The key store records other code hashes for the key's blob than the vouch names.
    error BlobMismatch(bytes32 pqKeyId);
    /// @notice Only the schedule that deployed this check registers a key through it.
    error OnlySchedule();
    /// @notice The schedule lists no standby key of the candidate as promotable.
    error NotPromotable(address candidate);
    /// @notice Only the vault's timelock gives a root vouch.
    error OnlyTimelock();
    /// @notice The vouch rests on no epoch that a key can store. Its voucher is a standby key that only its root vouch
    /// keeps promotable, since a strike marked every epoch it holds.
    error NoVouchKept(address voucher);

    /// @param vault_ The vault the deploying schedule's log heads follow.
    constructor(IStandbyVault vault_) {
        schedule = IStandbySchedule(msg.sender);
        vault = vault_;
        store = vault_.checkpointStore();
        lineage = new StandbyLineage(IStruckKeys(address(store)));
    }

    /// @notice The digest both halves of a vouching key pair sign for `vouch`, bound to this chain, the schedule's
    /// vault and registry, and the schedule (`standbyVouchDigest`).
    function vouchDigest(StandbyVouch memory vouch) public view returns (bytes32) {
        OperatorRegistry registry = schedule.registry();
        return standbyVouchDigest(block.chainid, address(registry.vault()), address(registry), address(schedule), vouch);
    }

    /// @notice Checks the registration by `vouch`'s candidate of a key pair. The pair is `vouch`'s key and
    /// `pqPublicKey`, a 1,952-byte ML-DSA-65 public key. `vouch` contains the code hashes of the ML-DSA-65 key's blob
    /// halves. Returns the key's PQ key id, the candidate's release, the voucher, and the signer epoch that vouched for
    /// the key. That epoch is the voucher's own while the voucher is the vault's signer. Otherwise it is the epoch that
    /// the schedule records for the voucher's key.
    /// @notice The check stores the epochs that the vouch rests on (`vouchesOf`), and records the voucher in its
    /// `lineage`. Only the schedule calls it (`OnlySchedule`). The candidate is registered with the schedule's
    /// registry (`NotRegistered` otherwise), the key is not zero, was never registered and never the vault's signer
    /// (`InvalidStandbyKey`), the vouch's expiry has not passed (`VouchExpired`), and the timelock approved the
    /// candidate's release for it (`ReleaseNotApproved`). Both halves of a vouching pair sign the vouch digest naming
    /// the release and the key's PQ key id, which it fills into `vouch`, and the code hashes: `signature`, ECDSA,
    /// recovers the vault's current signer or a standby key the schedule lists as promotable (`InvalidVouch`
    /// otherwise), and `pqSignature`, ML-DSA-65, verifies under that signer epoch's or that standby key pair's
    /// ML-DSA-65 key (`InvalidPqVouch` otherwise). A standby key with `StandbyLineage.MAX_DEPTH` keys in its own vouch
    /// chain vouches for no registration (`StandbyLineage.ChainTooDeep`). Then it stores the key's blob in the key store
    /// the vault's verifier reads, about 19.3M gas for a key not stored yet, whose code hashes must be the vouched ones
    /// (`BlobMismatch`). A key of another length reverts in the store.
    function check(
        StandbyVouch memory vouch,
        bytes calldata pqPublicKey,
        bytes calldata signature,
        bytes calldata pqSignature
    ) external returns (bytes32 pqKeyId, bytes32 release, address voucher, uint64 epoch) {
        if (msg.sender != address(schedule)) revert OnlySchedule();
        IStandbyVault custody;
        (release, custody) = _eligible(vouch);
        pqKeyId = keccak256(pqPublicKey);
        (vouch.release, vouch.pqKeyId) = (release, pqKeyId);
        (voucher, epoch) = _vouchRecorded(custody, vouch, signature, pqSignature);
        _storeBlob(custody.pqVerifier(), pqPublicKey, vouch);
    }

    /// @notice Adds the vault's current signer's vouch for `candidate`'s standby key, which the schedule must list as
    /// promotable (`NotPromotable` otherwise). Anyone may send it. The key then holds the signer's epoch, as `check`
    /// stores it for a registration that the signer vouched for.
    /// @notice The vouch is the one a registration of the key would carry, with its nonce and an expiry that has not
    /// passed (`VouchExpired`). Its digest names the release and the PQ key id that the schedule records for the key,
    /// and the code hashes that the key store records for its blob. Both halves of the vault's current signer pair sign
    /// it (`InvalidPqVouch` otherwise).
    /// @notice A vouch whose ECDSA half recovers any other key is rejected (`InvalidVouch`), before its ML-DSA-65 half
    /// is checked. This includes a promotable standby key. A standby key's vouch would pass on the epochs that the
    /// standby key holds. The key's vouch chain would not record it, so a strike of the standby key's later epoch would
    /// not exclude the key.
    function addVouch(
        address candidate,
        uint64 nonce,
        uint64 expiry,
        bytes calldata signature,
        bytes calldata pqSignature
    ) external {
        (StandbyVouch memory vouch, IStandbyVault custody) = _revouched(candidate, nonce, expiry);
        (address voucher,,) = ECDSA.tryRecover(vouchDigest(vouch), signature);
        if (voucher == address(0) || voucher != custody.checkpointSigner()) revert InvalidVouch(voucher);
        _vouchKept(custody, vouch, signature, pqSignature);
        emit StandbyVouched(candidate, vouch.key, voucher);
    }

    /// @dev Returns the vouch that `addVouch` checks for `candidate`'s promotable standby key, with `nonce` and
    /// `expiry`, and the vault that the schedule's registry follows.
    function _revouched(address candidate, uint64 nonce, uint64 expiry)
        private
        view
        returns (StandbyVouch memory vouch, IStandbyVault custody)
    {
        (address key, bytes32 pqKeyId, bytes32 release,,) = schedule.standbyOf(candidate);
        if (key == address(0) || schedule.promotable(candidate) != key) revert NotPromotable(candidate);
        if (expiry < block.timestamp) revert VouchExpired(expiry);
        custody = IStandbyVault(address(schedule.registry().vault()));
        IStandbyKeyStore keys = IStandbyKeyStore(address(custody.pqVerifier().keyStore()));
        (,, bytes32 codeHash0, bytes32 codeHash1) = keys.blobs(pqKeyId);
        vouch = StandbyVouch(candidate, key, pqKeyId, codeHash0, codeHash1, release, nonce, expiry);
    }

    /// @notice Gives standby key `key` a root vouch, stored as epoch 0. No strike marks it, and no later vouch takes its
    /// place. The key then stays promotable whatever epoch a strike marks, with two exceptions. It stops once it
    /// becomes the vault's signer, and once its vouch chain holds the signing key of a struck epoch
    /// (`StandbyLineage.struck`).
    /// @notice Only the vault's timelock calls it (`OnlyTimelock`), and the timelock can install a signer itself. The
    /// key may be one the schedule has yet to register, so the batch that approves a member's release can carry it. Its
    /// registration still needs a vouch that binds its ML-DSA-65 key. The zero address is refused (`InvalidStandbyKey`).
    function rootVouch(address key) external {
        if (msg.sender != vault.governance()) revert OnlyTimelock();
        if (key == address(0)) revert InvalidStandbyKey(key);
        kept[key] = _keep(kept[key], ROOT_FIELD);
        emit StandbyRootVouched(key);
    }

    /// @notice Returns whether the schedule never promotes standby key `key`. It never does once the vault installed
    /// the key as a signer. Nor does it while the key has no root vouch and a strike marked the epoch of every vouch
    /// the key holds. Nor does it once the key's vouch chain holds the signing key of a struck epoch
    /// (`StandbyLineage.struck`), whatever vouches the key holds.
    function excluded(address key) external view returns (bool) {
        uint256 fields = kept[key];
        for (uint256 i = 0; i < KEPT_VOUCHES; ++i) {
            uint64 field = uint64(fields >> (64 * i));
            if (field == ROOT_FIELD || (field != 0 && !store.epochStruck(field - 1))) {
                return lineage.struck(key) || vault.wasSigner(key);
            }
        }
        return true;
    }

    /// @notice The vouches that standby key `key` holds. `root` says whether it has a root vouch, and `epochs` lists the
    /// signer epochs of the others, struck ones included, in no particular order.
    function vouchesOf(address key) external view returns (bool root, uint64[] memory epochs) {
        uint256 fields = kept[key];
        uint64[] memory found = new uint64[](KEPT_VOUCHES);
        uint256 count;
        for (uint256 i = 0; i < KEPT_VOUCHES; ++i) {
            uint64 field = uint64(fields >> (64 * i));
            if (field == ROOT_FIELD) root = true;
            else if (field != 0) found[count++] = field - 1;
        }
        epochs = new uint64[](count);
        for (uint256 i = 0; i < count; ++i) {
            epochs[i] = found[i];
        }
    }

    /// @dev The voucher whose pair signs `vouch`'s digest with both halves, with the epoch that `check` returns and
    /// whether the voucher is the vault's signer. `signature` recovers the voucher, and `pqSignature` verifies under its
    /// ML-DSA-65 key through `custody`'s verifier (`check`).
    function _voucher(
        IStandbyVault custody,
        StandbyVouch memory vouch,
        bytes calldata signature,
        bytes calldata pqSignature
    ) private view returns (address voucher, uint64 epoch, bool signer) {
        bytes32 digest = vouchDigest(vouch);
        (voucher,,) = ECDSA.tryRecover(digest, signature);
        bytes32 pqKeyId;
        (pqKeyId, epoch, signer) = _voucherPq(custody, voucher);
        if (!PqCheck.accepts(custody.pqVerifier(), pqKeyId, digest, pqSignature)) revert InvalidPqVouch(voucher);
    }

    /// @dev Checks `vouch`'s signatures and stores for `vouch`'s key the epochs that the vouch rests on (`_keepVouch`).
    /// Returns the voucher, the epoch that `check` returns and whether the voucher is the vault's signer (`_voucher`).
    function _vouchKept(
        IStandbyVault custody,
        StandbyVouch memory vouch,
        bytes calldata signature,
        bytes calldata pqSignature
    ) private returns (address voucher, uint64 epoch, bool signer) {
        (voucher, epoch, signer) = _voucher(custody, vouch, signature, pqSignature);
        _keepVouch(vouch.key, voucher, epoch, signer);
    }

    /// @dev Runs `_vouchKept` for a registration, and records the voucher of `vouch`'s key in the lineage
    /// (`StandbyLineage.record`). Returns the voucher and the epoch that `check` returns.
    function _vouchRecorded(
        IStandbyVault custody,
        StandbyVouch memory vouch,
        bytes calldata signature,
        bytes calldata pqSignature
    ) private returns (address voucher, uint64 epoch) {
        bool signer;
        (voucher, epoch, signer) = _vouchKept(custody, vouch, signature, pqSignature);
        lineage.record(vouch.key, voucher, signer);
    }

    /// @dev Stores for `key` the epochs that a vouch by `voucher` rests on. A vouch by the vault's signer (`signer`)
    /// rests on `epoch`, the signer's epoch. A vouch by a standby key rests on each epoch that the voucher's key holds
    /// and no strike has marked. It never rests on the voucher's root vouch. Reverts `NoVouchKept` when the vouch rests
    /// on no epoch.
    function _keepVouch(address key, address voucher, uint64 epoch, bool signer) private {
        uint256 fields = kept[key];
        if (signer) {
            fields = _keep(fields, epoch + 1);
        } else {
            uint256 from = kept[voucher];
            bool rests;
            for (uint256 i = 0; i < KEPT_VOUCHES; ++i) {
                uint64 field = uint64(from >> (64 * i));
                if (field > ROOT_FIELD && !store.epochStruck(field - 1)) {
                    (fields, rests) = (_keep(fields, field), true);
                }
            }
            if (!rests) revert NoVouchKept(voucher);
        }
        kept[key] = fields;
    }

    /// @dev Returns `fields` with `field` stored in it. It returns `fields` unchanged when `fields` already holds
    /// `field`. Otherwise `field` takes the first of these places:
    /// 1. an empty place;
    /// 2. a struck epoch's place;
    /// 3. the lowest epoch's place, when `field` is higher or is the root vouch's.
    /// The root vouch's place is never taken, and a full set of higher epochs leaves `fields` unchanged.
    function _keep(uint256 fields, uint64 field) private view returns (uint256) {
        (uint256 place, uint256 rank) = (KEPT_VOUCHES, type(uint256).max);
        for (uint256 i = 0; i < KEPT_VOUCHES; ++i) {
            uint64 held = uint64(fields >> (64 * i));
            if (held == field) return fields;
            if (held == ROOT_FIELD) continue;
            // An empty place ranks first, then a struck epoch's, then each other epoch's by its epoch.
            uint256 heldRank = held == 0 ? 0 : store.epochStruck(held - 1) ? 1 : uint256(held) + 1;
            if (heldRank < rank) (place, rank) = (i, heldRank);
        }
        if (place == KEPT_VOUCHES || (rank > 1 && field != ROOT_FIELD && field <= rank - 1)) return fields;
        uint256 shift = 64 * place;
        return (fields & ~(uint256(type(uint64).max) << shift)) | (uint256(field) << shift);
    }

    /// @dev Stores `pqPublicKey`'s blob in `verifier`'s key store, and reverts `BlobMismatch` unless the store records
    /// `vouch`'s code hashes for `vouch`'s PQ key id.
    function _storeBlob(PqVerifier verifier, bytes calldata pqPublicKey, StandbyVouch memory vouch) private {
        IStandbyKeyStore keyStore = IStandbyKeyStore(address(verifier.keyStore()));
        keyStore.deploy(pqPublicKey);
        (,, bytes32 codeHash0, bytes32 codeHash1) = keyStore.blobs(vouch.pqKeyId);
        if (codeHash0 != vouch.codeHash0 || codeHash1 != vouch.codeHash1) revert BlobMismatch(vouch.pqKeyId);
    }

    /// @dev The release of `vouch`'s candidate, once it may register `vouch`'s key until `vouch`'s expiry (`check`), and
    /// the schedule's vault.
    function _eligible(StandbyVouch memory vouch) private view returns (bytes32 release, IStandbyVault custody) {
        OperatorRegistry registry = schedule.registry();
        custody = IStandbyVault(address(registry.vault()));
        OperatorRegistry.Candidate memory registered = registry.candidateOf(vouch.candidate);
        if (registered.adminKey == address(0)) revert NotRegistered();
        address key = vouch.key;
        if (key == address(0) || schedule.standbyHolder(key) != address(0) || custody.wasSigner(key)) {
            revert InvalidStandbyKey(key);
        }
        if (vouch.expiry < block.timestamp) revert VouchExpired(vouch.expiry);
        release = registered.release;
        if (!registry.releaseApproved(keccak256(abi.encode(vouch.candidate, release)))) {
            revert ReleaseNotApproved(release);
        }
    }

    /// @dev The PQ key id of `voucher`'s ML-DSA-65 key, the epoch `check` returns and whether `voucher` is the vault's
    /// signer: the vault's current signer epoch's, or a promotable standby key pair's. Reverts `InvalidVouch` for any
    /// other voucher, zero, the address a malformed signature recovers, included.
    function _voucherPq(IStandbyVault custody, address voucher)
        private
        view
        returns (bytes32 pqKeyId, uint64 epoch, bool signer)
    {
        if (voucher != address(0) && voucher == custody.checkpointSigner()) {
            return (custody.checkpointSignerPq(), custody.signerEpoch(), true);
        }
        address holder = schedule.standbyHolder(voucher);
        if (voucher == address(0) || schedule.promotable(holder) != voucher) revert InvalidVouch(voucher);
        (, pqKeyId,,, epoch) = schedule.standbyOf(holder);
    }
}
