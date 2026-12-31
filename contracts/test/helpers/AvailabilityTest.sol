// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "../../src/Availability.sol";
import {BondEscrow} from "../../src/BondEscrow.sol";
import {CheckpointHolds} from "../../src/CheckpointHolds.sol";
import {CheckpointStore} from "../../src/CheckpointStore.sol";
import {Vault} from "../../src/Vault.sol";
import {MockUSDC} from "../mocks/MockUSDC.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "../mocks/MockPqVerifier.sol";
import {GovernanceTest} from "./GovernanceTest.sol";
import {
    CHALLENGE_WINDOW,
    MAX_INTERVAL,
    STAMP_TOLERANCE,
    YOUNG_CAP_BPS,
    YOUNG_FOR,
    nextCheckpoint,
    signCheckpoint
} from "./CheckpointSigning.sol";
import {RangeBuilder} from "./RangeBuilder.sol";
import {TreeBuilder} from "./TreeBuilder.sol";
import {Vaults} from "./Vaults.sol";
import {BOND_BURN_BPS} from "./BondBurnTerms.sol";

/// @notice A vault naming its holds, an availability contract over a bond escrow at the interim values and a second
/// dispute contract the tests act as, and a log of tick commands whose prefixes and points the checkpoints commit.
abstract contract AvailabilityTest is GovernanceTest {
    uint256 internal constant KEY = 0x1234;
    uint256 internal constant NEXT_KEY = 0x5678;
    /// The interim values: the availability bond, the deadline and the publisher's gas rate, and the escrow's others.
    uint256 internal constant BOND = 5_000e6;
    uint64 internal constant DEADLINE = 2 hours;
    uint256 internal constant GAS_RATE = 64;
    uint8 internal constant APPROVAL_LEAF = 32;

    MockUSDC internal usdc;
    Vault internal vault;
    CheckpointStore internal store;
    CheckpointHolds internal holds;
    BondEscrow internal escrow;
    Availability internal availability;

    address internal disputer = makeAddr("dispute contract");
    address internal challenger = makeAddr("challenger");
    address internal publisher = makeAddr("publisher");
    address internal trader = makeAddr("trader");

    /// @dev The log: each command's entry and the prefix after it, by seq.
    bytes[] internal entries;
    bytes32[] internal prefixes;
    /// @dev Each posted checkpoint's points, by seq.
    mapping(uint64 seq => Availability.Point[]) internal pointsOf;
    bytes32[] internal keys;
    bytes32[] internal values;

    function setUp() public virtual {
        vm.warp(1_800_000_000);
        governance = _deployGovernance();
        usdc = new MockUSDC();
        uint256 nonce = vm.getNonce(address(this));
        address predictedHolds = vm.computeCreateAddress(address(this), nonce + 1);
        address predictedAvailability = vm.computeCreateAddress(address(this), nonce + 3);
        address[] memory disputes = new address[](2);
        (disputes[0], disputes[1]) = (predictedAvailability, disputer);
        vault = Vaults.deploy(
            usdc,
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            CheckpointStore.Terms(
                STAMP_TOLERANCE,
                CHALLENGE_WINDOW,
                YOUNG_CAP_BPS,
                YOUNG_FOR,
                CheckpointHolds(predictedHolds),
                MAX_INTERVAL
            ),
            disputes
        );
        holds = new CheckpointHolds(vault);
        escrow = new BondEscrow(usdc, address(vault), BOND, 25_000e6, 25_000e6, 2_000, 8, 30 days);
        availability = new Availability(vault, escrow, DEADLINE, GAS_RATE, BOND_BURN_BPS);
        require(address(availability) == predictedAvailability, "the availability contract is named");
        store = vault.checkpointStore();
        usdc.mint(address(vault), 1_000_000e6);
        _fund(challenger);
    }

    /// @dev Funds `account` for several bonds and approves the availability contract for them.
    function _fund(address account) internal {
        usdc.mint(account, 100 * BOND);
        vm.prank(account);
        usdc.approve(address(availability), type(uint256).max);
    }

    /// @dev Appends tick commands to the log until it holds `seq`.
    function _logThrough(uint64 seq) internal {
        while (entries.length <= seq) _append(RangeBuilder.tick(uint64(entries.length)));
    }

    /// @dev Appends `entry`, the command at the next seq, sealed in the v2 format.
    function _append(bytes memory entry) internal {
        _appendWith(entry, RangeBuilder.identity(entry));
    }

    /// @dev Appends `entry` with command identity `id`.
    function _appendWith(bytes memory entry, bytes32 id) internal {
        bytes32 previous = prefixes.length == 0 ? bytes32(0) : prefixes[prefixes.length - 1];
        entries.push(entry);
        prefixes.push(RangeBuilder.extend(previous, id));
    }

    /// @dev Posts the checkpoint at `seq` over the vault's latest, signed by `key`, its prefix and points the log's,
    /// with a point after each seq in `between` and its state root `root`.
    function _postAt(uint64 seq, uint64[] memory between, bytes32 root, uint256 key) internal {
        _logThrough(seq);
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, seq, root);
        delete pointsOf[seq];
        Availability.Point[] storage points = pointsOf[seq];
        points.push(c.hasParent ? _point(c.parentSeq) : Availability.Point(0, bytes32(0)));
        for (uint256 i; i < between.length; ++i) {
            points.push(_point(between[i]));
        }
        points.push(_point(seq));
        (c.prefix, c.points) = (prefixes[seq], RangeBuilder.root(points));
        store.postCheckpoint(c, signCheckpoint(address(vault), c, key), "");
    }

    /// @dev Posts the checkpoint at `seq` over the vault's latest, signed by `KEY`, its prefix the log's and its points
    /// `points`, whatever they are, and a state root of its own.
    function _postPoints(uint64 seq, Availability.Point[] memory points) internal {
        _logThrough(seq);
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, seq, keccak256(abi.encode("root", seq)));
        delete pointsOf[seq];
        for (uint256 i; i < points.length; ++i) {
            pointsOf[seq].push(points[i]);
        }
        (c.prefix, c.points) = (prefixes[seq], RangeBuilder.root(points));
        store.postCheckpoint(c, signCheckpoint(address(vault), c, KEY), "");
    }

    /// @dev A vault whose store names no holds, with no dispute contracts.
    function _vaultWithNoHolds() internal returns (Vault) {
        return Vaults.deploy(
            usdc,
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            CheckpointStore.Terms(
                STAMP_TOLERANCE, CHALLENGE_WINDOW, YOUNG_CAP_BPS, YOUNG_FOR, CheckpointHolds(address(0)), MAX_INTERVAL
            ),
            new address[](0)
        );
    }

    /// @dev `_postAt` with a point after every tenth command between, and a state root of its own.
    function _post(uint64 seq) internal {
        uint64 from = store.hasCheckpoint() ? store.latestSeq() + 1 : 1;
        uint64 count;
        for (uint64 s = from; s < seq; ++s) {
            if (s % 10 == 0) ++count;
        }
        uint64[] memory between = new uint64[](count);
        uint256 i;
        for (uint64 s = from; s < seq; ++s) {
            if (s % 10 == 0) between[i++] = s;
        }
        _postAt(seq, between, keccak256(abi.encode("root", seq)), KEY);
    }

    function _point(uint64 seq) internal view returns (Availability.Point memory) {
        return Availability.Point(seq, prefixes[seq]);
    }

    /// @dev The subject of range `index` of the posting the vault holds at `seq`.
    function _subject(uint64 seq, uint32 index) internal view returns (bytes32) {
        CheckpointStore.Stored memory record = store.checkpointAt(seq);
        return availability.subjectOf(seq, record.epoch, record.postedAt, record.points, index);
    }

    /// @dev Opens a challenge of checkpoint `seq`'s range `index` as the challenger. The challenge's maximum bond is the
    /// current availability bond, in the same way as a challenger that has just read the bond.
    function _challenge(uint64 seq, uint32 index) internal returns (uint256 id) {
        uint256 bond = _bond();
        vm.prank(challenger);
        id = availability.challenge(seq, index, bond);
    }

    /// @dev Returns the current availability bond, which a challenger reads before it challenges.
    function _bond() internal view returns (uint256) {
        return escrow.bondOf(BondEscrow.Kind.Availability);
    }

    /// @dev The entries of checkpoint `seq`'s range `index`.
    function _rangeEntries(uint64 seq, uint256 index) internal view returns (bytes[] memory range) {
        Availability.Point[] storage points = pointsOf[seq];
        (Availability.Point memory start, Availability.Point memory end) = (points[index], points[index + 1]);
        uint64 first = start.seq == 0 && start.prefix == 0 ? 0 : start.seq + 1;
        range = new bytes[](end.seq + 1 - first);
        for (uint256 i; i < range.length; ++i) {
            range[i] = entries[first + i];
        }
    }

    /// @dev Bounds challenge `id`, of checkpoint `seq`'s range `index`, and publishes it whole as the publisher.
    function _answer(uint256 id, uint64 seq, uint256 index) internal {
        availability.bound(id, RangeBuilder.bounds(pointsOf[seq], index));
        vm.prank(publisher);
        availability.publish(id, RangeBuilder.pieces(_rangeEntries(seq, index)));
    }

    /// @dev Adds the trader's approval at `nonce` for `amount` to the tree the next checkpoint's root commits.
    function _approvalLeaf(uint64 nonce, uint256 amount) internal returns (uint256 index) {
        index = keys.length;
        keys.push(keccak256(abi.encodePacked(APPROVAL_LEAF, trader, nonce)));
        values.push(keccak256(abi.encode(trader, amount, nonce, uint64(1))));
    }

    /// @dev Posts the checkpoint at `seq` with the approval tree as its root.
    function _postTree(uint64 seq) internal {
        _postAt(seq, new uint64[](0), TreeBuilder.root(keys, values), KEY);
    }

    /// @dev Pays the trader's approval at `nonce` against checkpoint `checkpointSeq` under the first epoch's
    /// authorization; it calls nothing before `withdraw`, which an expected revert takes.
    function _withdraw(uint64 nonce, uint256 amount, uint64 checkpointSeq, uint256 index) internal {
        Vault.Withdrawal memory withdrawal =
            Vault.Withdrawal(trader, amount, nonce, 1, 1, uint64(block.timestamp), uint64(block.timestamp + 1 days));
        bytes32[] memory proof = TreeBuilder.proof(keys, values, index);
        bytes memory signature = _signWithdrawal(withdrawal, KEY);
        vault.withdraw(withdrawal, checkpointSeq, proof, signature, "");
    }

    function _signWithdrawal(Vault.Withdrawal memory withdrawal, uint256 key) internal view returns (bytes memory) {
        bytes32 domain = keccak256(
            abi.encode(
                keccak256("EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)"),
                keccak256("EngineWithdrawal"),
                keccak256("1"),
                block.chainid,
                address(vault)
            )
        );
        bytes32 structHash = keccak256(
            abi.encode(
                keccak256(
                    "Withdrawal(address account,uint256 amount,uint64 nonce,uint64 approvedSeq,uint64 signerEpoch,uint64 issuedAt,uint64 expiresAt)"
                ),
                withdrawal.account,
                withdrawal.amount,
                withdrawal.nonce,
                withdrawal.approvedSeq,
                withdrawal.signerEpoch,
                withdrawal.issuedAt,
                withdrawal.expiresAt
            )
        );
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(key, keccak256(abi.encodePacked(hex"1901", domain, structHash)));
        return abi.encodePacked(r, s, v);
    }
}
