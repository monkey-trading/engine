// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {SeedReceiver} from "./SeedReceiver.sol";
import {SeedSchedule} from "./SeedSchedule.sol";

/// @notice Arbitrum's delayed inbox on Ethereum, as far as a retryable ticket needs it.
interface IInbox {
    function createRetryableTicket(
        address to,
        uint256 l2CallValue,
        uint256 maxSubmissionCost,
        address excessFeeRefundAddress,
        address callValueRefundAddress,
        uint256 gasLimit,
        uint256 maxFeePerGas,
        bytes calldata data
    ) external payable returns (uint256);
}

/// @title SeedRelay
/// @notice Proves on Ethereum the RANDAO mix at the end of the beacon epoch `SeedSchedule` fixes for
/// a turn, and sends it to the `SeedReceiver` on Arbitrum as a retryable ticket. Anyone may relay: the
/// proof alone decides what is sent, so every relay of a turn sends the same seed.
/// @dev The proof, against a beacon block root the EIP-4788 contract holds:
/// - the header hashes to that root (`hash_tree_root` of a `BeaconBlockHeader`);
/// - its state's `fork.current_version` is one this relay was deployed to accept, each with the layout of
///   its `BeaconState`, which fixes where `fork` and `randao_mixes` sit; any other fork is refused, since
///   one that changed the layout would make the same generalized index name another field, so a fork whose
///   version was not listed at deployment stops relays until a new relay and receiver are deployed;
/// - its slot is past the epoch's last slot, and before the slot at which `randao_mixes` reuses the
///   epoch's index, so the state holds that epoch's final mix;
/// - `randao_mixes[epoch % 65536]` is the seed.
/// The layouts are those of the consensus specifications at v1.7.0-beta.5: from Electra, the state's
/// fields fill a 64-leaf tree; from Gloas, the state is a progressive container (EIP-7495) whose fields
/// sit in subtrees of 1, 4, 16 and 64 leaves, beside the root of its active fields.
/// Each branch is checked with the consensus specification's `is_valid_merkle_branch` over SHA-256.
///
/// What it trusts:
/// - Ethereum's consensus, for the beacon roots the EIP-4788 contract records, which hold about 27
///   hours of blocks; the RANDAO mix itself is biasable by the proposers of the epoch's last slots,
///   each of whom can withhold its block.
/// - Arbitrum's delayed inbox: the sequencer includes the message, or anyone force-includes it after
///   Arbitrum's delay, before the turn's draw deadline. A message that misses the deadline is
///   refused, and the turn draws from `SeedReceiver`'s fallback.
/// - At least one relayer: nothing here runs by itself.
/// The ticket's beneficiary is the receiver, which cannot cancel a ticket, so a ticket whose
/// automatic redemption fails stays redeemable by anyone until it expires. That holds only while the
/// receiver's address has no code on Ethereum: Arbitrum's Inbox aliases a refund address that has code
/// there, and whoever controls that alias could cancel a ticket. The deployment checks that the address
/// is empty before it deploys the relay, and the deployer must never deploy a contract at that address on
/// Ethereum afterwards. No key administers this contract.
contract SeedRelay is SeedSchedule {
    /// @notice The EIP-4788 beacon block root contract, at the same address on every network that has it.
    address public constant BEACON_ROOTS = 0x000F3df6D732807Ef1319fB7B8bB8522d0Beac02;

    /// @notice How a fork's `BeaconState` is merkleized: `Electra` for Electra and Fulu, whose fields fill
    /// a 64-leaf tree; `Gloas` for Gloas, a progressive container. `None` marks a fork not accepted.
    enum Layout {
        None,
        Electra,
        Gloas
    }

    /// @notice Generalized indices in the state's tree: `fork.current_version` (`fork`, field 3, then the
    /// second of `Fork`'s 4 leaves), and `randao_mixes` (field 13). In the Electra layout field `i` is node
    /// `64 + i`. In the Gloas layout the root's left child is the fields' progressive tree and its right
    /// child the active fields, and field 3 is node 42 and field 13 node 360.
    uint256 internal constant ELECTRA_FORK_VERSION_GINDEX = 269;
    uint256 internal constant ELECTRA_RANDAO_MIXES_GINDEX = 77;
    uint256 internal constant GLOAS_FORK_VERSION_GINDEX = 169;
    uint256 internal constant GLOAS_RANDAO_MIXES_GINDEX = 360;
    /// @notice `randao_mixes` holds `EPOCHS_PER_HISTORICAL_VECTOR` mixes, a 2^16-leaf tree.
    uint256 internal constant EPOCHS_PER_HISTORICAL_VECTOR = 65536;

    /// @notice A beacon block header, whose `hash_tree_root` is its block's root.
    struct BeaconBlockHeader {
        uint64 slot;
        uint64 proposerIndex;
        bytes32 parentRoot;
        bytes32 stateRoot;
        bytes32 bodyRoot;
    }

    /// @notice What proves a seed: the time of an execution block whose EIP-4788 entry is `header`'s
    /// root, and two branches up to `header.stateRoot`, each from the leaf to the root.
    struct Witness {
        uint64 timestamp;
        BeaconBlockHeader header;
        bytes4 forkVersion;
        bytes32[] forkProof;
        bytes32 seed;
        bytes32[] seedProof;
    }

    /// @notice The retryable ticket's fees, which the Inbox checks against `msg.value`; what the
    /// ticket does not spend is refunded on Arbitrum to the caller.
    struct Fees {
        uint256 maxSubmissionCost;
        uint256 gasLimit;
        uint256 maxFeePerGas;
    }

    /// @notice Arbitrum's delayed inbox.
    IInbox public immutable inbox;
    /// @notice The `SeedReceiver` on Arbitrum.
    address public immutable receiver;
    /// @notice The layout of each fork version's states this relay reads; `None` for any other version.
    mapping(bytes4 version => Layout) public forkLayout;

    /// @notice The Inbox accepted the retryable ticket that carries `seed` for `turn`. This reports a ticket
    /// sent, not a seed delivered: the ticket's automatic redemption on Arbitrum may still fail, for one,
    /// when `fees.gasLimit` is too low, and then no seed is recorded until the ticket is redeemed or the
    /// seed is relayed again. `SeedReceiver.SeedRecorded` is the delivery event.
    event SeedRelayed(uint64 indexed turn, uint64 epoch, bytes32 seed, uint256 ticket);

    error ZeroAddress();
    error NoForks();
    error DrawDeadlinePassed(uint64 turn, uint64 deadline);
    error BeaconRootUnavailable(uint64 timestamp);
    error HeaderMismatch(bytes32 beaconRoot, bytes32 headerRoot);
    error EpochNotEnded(uint64 epoch, uint64 slot);
    error MixOverwritten(uint64 epoch, uint64 slot);
    error ForkNotAccepted(bytes4 version);
    error ForkListedTwice(bytes4 version);
    error InvalidForkProof();
    error InvalidSeedProof();

    /// @param electraForks The fork versions whose states have the Electra layout.
    /// @param gloasForks The fork versions whose states have the Gloas layout.
    constructor(
        IInbox inbox_,
        address receiver_,
        uint64 genesisTime,
        uint64 turnLength_,
        bytes4[] memory electraForks,
        bytes4[] memory gloasForks
    ) SeedSchedule(genesisTime, turnLength_) {
        if (address(inbox_) == address(0) || receiver_ == address(0)) {
            revert ZeroAddress();
        }
        if (electraForks.length + gloasForks.length == 0) revert NoForks();
        inbox = inbox_;
        receiver = receiver_;
        accept(electraForks, Layout.Electra);
        accept(gloasForks, Layout.Gloas);
    }

    /// @notice Proves turn `turn`'s seed and sends it to the receiver; `msg.value` pays the ticket.
    /// @dev A turn may be relayed again; the receiver records only the first delivery (`AlreadyRelayed`).
    /// @return ticket The retryable ticket's number in the Inbox.
    function relay(uint64 turn, Witness calldata witness, Fees calldata fees)
        external
        payable
        returns (uint256 ticket)
    {
        uint64 deadline = drawDeadline(turn);
        if (block.timestamp >= deadline) revert DrawDeadlinePassed(turn, deadline);
        uint64 epoch = seedEpoch(turn);
        verify(epoch, witness);
        ticket = send(abi.encodeCall(SeedReceiver.receiveSeed, (turn, epoch, witness.seed)), fees);
        emit SeedRelayed(turn, epoch, witness.seed, ticket);
    }

    /// @dev Records `versions` as forks whose states have layout `tree`; a version is listed once, never zero.
    function accept(bytes4[] memory versions, Layout tree) internal {
        for (uint256 i = 0; i < versions.length; ++i) {
            bytes4 version = versions[i];
            if (version == bytes4(0)) revert ForkNotAccepted(version);
            if (forkLayout[version] != Layout.None) revert ForkListedTwice(version);
            forkLayout[version] = tree;
        }
    }

    /// @dev Sends `data` to the receiver as a retryable ticket paid with `msg.value`. The caller gets
    /// the unspent fees on Arbitrum; the receiver is the beneficiary, so no one can cancel the ticket while its
    /// address has no code on Ethereum.
    function send(bytes memory data, Fees calldata fees) internal returns (uint256) {
        return inbox.createRetryableTicket{value: msg.value}(
            receiver, 0, fees.maxSubmissionCost, msg.sender, receiver, fees.gasLimit, fees.maxFeePerGas, data
        );
    }

    /// @dev Reverts unless `witness` proves `witness.seed` is the RANDAO mix at the end of `epoch`.
    function verify(uint64 epoch, Witness calldata witness) internal view {
        BeaconBlockHeader calldata header = witness.header;
        bytes32 beaconRoot = beaconRootAt(witness.timestamp);
        bytes32 headerRoot = hashTreeRoot(header);
        if (headerRoot != beaconRoot) revert HeaderMismatch(beaconRoot, headerRoot);
        // The state is the one after the block at `header.slot`. Once past the epoch's last slot,
        // `randao_mixes[epoch % 65536]` holds the epoch's final mix until epoch `epoch + 65536` reuses it.
        if (header.slot < (uint256(epoch) + 1) * SLOTS_PER_EPOCH) revert EpochNotEnded(epoch, header.slot);
        if (header.slot >= (uint256(epoch) + EPOCHS_PER_HISTORICAL_VECTOR) * SLOTS_PER_EPOCH) {
            revert MixOverwritten(epoch, header.slot);
        }
        Layout tree = forkLayout[witness.forkVersion];
        if (tree == Layout.None) revert ForkNotAccepted(witness.forkVersion);
        (uint256 forkIndex, uint256 mixesIndex) = tree == Layout.Gloas
            ? (GLOAS_FORK_VERSION_GINDEX, GLOAS_RANDAO_MIXES_GINDEX)
            : (ELECTRA_FORK_VERSION_GINDEX, ELECTRA_RANDAO_MIXES_GINDEX);
        // An SSZ `Version` is four bytes, left-aligned in its chunk.
        if (!isValidMerkleBranch(bytes32(witness.forkVersion), witness.forkProof, forkIndex, header.stateRoot)) {
            revert InvalidForkProof();
        }
        uint256 seedIndex = mixesIndex * EPOCHS_PER_HISTORICAL_VECTOR + epoch % EPOCHS_PER_HISTORICAL_VECTOR;
        if (!isValidMerkleBranch(witness.seed, witness.seedProof, seedIndex, header.stateRoot)) {
            revert InvalidSeedProof();
        }
    }

    /// @dev The parent beacon block root of the execution block at `timestamp`, from EIP-4788's ring
    /// buffer, which refuses a time it holds no entry for.
    function beaconRootAt(uint64 timestamp) internal view returns (bytes32) {
        (bool ok, bytes memory root) = BEACON_ROOTS.staticcall(abi.encode(timestamp));
        if (!ok || root.length != 32) revert BeaconRootUnavailable(timestamp);
        return abi.decode(root, (bytes32));
    }

    /// @dev SSZ `hash_tree_root` of a `BeaconBlockHeader`: its five fields as the leaves of an
    /// 8-leaf tree, integers little-endian.
    function hashTreeRoot(BeaconBlockHeader calldata header) internal pure returns (bytes32) {
        bytes32 zero = sha256(abi.encodePacked(bytes32(0), bytes32(0)));
        return sha256(
            abi.encodePacked(
                sha256(
                    abi.encodePacked(
                        sha256(abi.encodePacked(littleEndian(header.slot), littleEndian(header.proposerIndex))),
                        sha256(abi.encodePacked(header.parentRoot, header.stateRoot))
                    )
                ),
                sha256(abi.encodePacked(sha256(abi.encodePacked(header.bodyRoot, bytes32(0))), zero))
            )
        );
    }

    /// @dev An SSZ `uint64` chunk: the value's eight bytes, least significant first, then zeros.
    function littleEndian(uint64 value) internal pure returns (bytes32) {
        uint256 reversed;
        for (uint256 i = 0; i < 8; ++i) {
            reversed = (reversed << 8) | ((value >> (8 * i)) & 0xff);
        }
        return bytes32(reversed << 192);
    }

    /// @dev The consensus specification's `is_valid_merkle_branch` at generalized index `gindex`: `branch`
    /// runs from the leaf up and holds exactly one sibling per level below the root, and each bit of
    /// `gindex` below its leading one, lowest first, puts the running hash on the right of its sibling.
    function isValidMerkleBranch(bytes32 leaf, bytes32[] calldata branch, uint256 gindex, bytes32 root)
        internal
        pure
        returns (bool)
    {
        bytes32 value = leaf;
        uint256 level = 0;
        for (; gindex > 1; gindex >>= 1) {
            if (level == branch.length) return false;
            value = gindex & 1 == 1
                ? sha256(abi.encodePacked(branch[level], value))
                : sha256(abi.encodePacked(value, branch[level]));
            ++level;
        }
        return level == branch.length && value == root;
    }
}
