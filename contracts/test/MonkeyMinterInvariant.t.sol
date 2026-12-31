// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {TimelockController} from "@openzeppelin-contracts/governance/TimelockController.sol";

import {MonkeyMinter} from "../src/MonkeyMinter.sol";
import {MonkeyToken} from "../src/MonkeyToken.sol";
import {Vault} from "../src/Vault.sol";
import {GovernanceTest} from "./helpers/GovernanceTest.sol";
import {TreeBuilder} from "./helpers/TreeBuilder.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {checkpointTerms, postNextCheckpoint} from "./helpers/CheckpointSigning.sol";
import {Vaults} from "./helpers/Vaults.sol";

/// @dev Two vaults, each posting roots whose entitlements grow, signers rotated and retired, and the
/// minter moved between them whenever the timelock asks; a launch vault's growth starts from what
/// the other last proved, as a carried log's does. Every claim names a root of either vault at any of
/// its recorded seqs, so a proof the followed vault does not hold is tried too; its outcome is
/// predicted from the vault the minter follows and the emissions released by the block's time, which
/// entitlements often run ahead of, and a refused claim must mint nothing.
contract MonkeyMinterHandler is GovernanceTest {
    uint256 private constant FIRST_KEY = 0x1234;
    uint8 private constant ENTITLEMENT_LEAF = 8;

    MonkeyMinter private minter;
    MonkeyToken private monkey;
    Vault[2] private vaults;
    uint256[2] private signerKeys;
    address[3] private actors = [makeAddr("alice"), makeAddr("bob"), makeAddr("carol")];

    /// @dev Each vault's newest entitlement for each actor, and every root it posted with its leaves.
    mapping(uint256 vaultIndex => uint256[3] amounts) private newest;
    mapping(uint256 vaultIndex => uint64[] seqs) private seqsOf;
    mapping(uint256 vaultIndex => mapping(uint64 seq => uint256[3] amounts)) private amountsAt;
    mapping(uint256 vaultIndex => mapping(uint64 seq => bytes32 root)) private rootAt;

    /// @notice The highest entitlement any root of either vault proved for each actor.
    uint256[3] public highestProven;
    /// @notice What each actor has burned of its MONKEY.
    uint256[3] public burned;
    uint256 public moves;
    uint256 public mints;
    /// @notice Mints against a root of the vault a move named.
    uint256 public mintsAfterMove;

    constructor(MonkeyMinter minter_, Vault[2] memory vaults_, TimelockController timelock) {
        minter = minter_;
        monkey = minter_.monkey();
        vaults = vaults_;
        signerKeys = [FIRST_KEY, FIRST_KEY + 10];
        governance = timelock;
    }

    function post(uint256 seed, bool onOther) external {
        uint256 index = _index(onOther);
        Vault vault = vaults[index];
        if (vault.checkpointSigner() == address(0)) return;
        uint256[3] memory amounts = newest[index];
        for (uint256 i; i < actors.length; ++i) {
            uint256 draw = uint256(keccak256(abi.encode(seed, i)));
            // An entitlement only grows, sometimes by nothing.
            amounts[i] += draw % 3 == 0 ? 0 : bound(draw >> 8, 1, 1e24);
            if (amounts[i] > highestProven[i]) highestProven[i] = amounts[i];
        }
        newest[index] = amounts;
        uint64 seq = vault.hasCheckpoint() ? vault.latestSeq() + 1 : uint64(bound(seed, 0, 1));
        amountsAt[index][seq] = amounts;
        seqsOf[index].push(seq);
        (bytes32[] memory keys, bytes32[] memory values) = _leaves(amounts);
        bytes32 root = TreeBuilder.root(keys, values);
        rootAt[index][seq] = root;
        _sign(vault, signerKeys[index], seq, root);
    }

    /// @dev Claims with a proof from either vault's root at one of its seqs, relayed by anyone.
    function claim(uint256 actorSeed, uint256 seqSeed, bool fromOther) external {
        uint256 index = _index(fromOther);
        uint64[] storage seqs = seqsOf[index];
        if (seqs.length == 0) return;
        _claim(index, actorSeed % actors.length, seqs[seqSeed % seqs.length]);
    }

    /// @dev Claims at the followed vault's newest root, the one most likely to mint.
    function claimNewest(uint256 actorSeed) external {
        uint256 index = _index(false);
        uint64[] storage seqs = seqsOf[index];
        if (seqs.length == 0) return;
        _claim(index, actorSeed % actors.length, seqs[seqs.length - 1]);
    }

    /// @dev Claims for `actor` with the proof from vault `index`'s root at `seq`, predicting the outcome
    /// from the vault the minter follows.
    function _claim(uint256 index, uint256 actor, uint64 seq) private {
        address account = actors[actor];
        uint256 entitled = amountsAt[index][seq][actor];
        (bytes32[] memory keys, bytes32[] memory values) = _leaves(amountsAt[index][seq]);
        bytes32[] memory siblings = TreeBuilder.proof(keys, values, actor);
        uint256 claimed = minter.emissionsClaimed(account);
        // The handler mints only through claims. It burns only through its `burn` action. The supply and what was burned
        // therefore add up to the minter's total.
        uint256 totalBefore = minter.totalClaimed();
        uint256 released = minter.released(block.timestamp);

        bool refused = true;
        Vault followed = minter.vault();
        try followed.claimRoot(seq) returns (bytes32 root) {
            if (root != rootAt[index][seq]) {
                vm.expectRevert(MonkeyMinter.InvalidEntitlementProof.selector);
            } else if (entitled <= claimed) {
                vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.NothingToClaim.selector, entitled, claimed));
            } else if (entitled - claimed > released - totalBefore) {
                vm.expectRevert(
                    abi.encodeWithSelector(
                        MonkeyMinter.PastReleased.selector, entitled - claimed, totalBefore, released
                    )
                );
            } else {
                refused = false;
            }
        } catch (bytes memory reason) {
            vm.expectRevert(reason);
        }
        uint256 amount = minter.claimEmissions(account, entitled, seq, siblings);
        if (refused) {
            assertEq(monkey.totalSupply() + totalBurned(), totalBefore, "a refused claim mints nothing");
            assertEq(minter.emissionsClaimed(account), claimed, "a refused claim moves no record");
            assertEq(minter.totalClaimed(), totalBefore, "a refused claim moves no total");
            return;
        }
        assertEq(amount, entitled - claimed, "a claim mints what its root adds to the record");
        assertEq(monkey.totalSupply() + totalBurned(), totalBefore + amount);
        assertEq(minter.totalClaimed(), totalBefore + amount);
        mints++;
        if (moves != 0) mintsAfterMove++;
    }

    /// @dev Burns part of an actor's MONKEY, which lowers the supply and frees room under the cap. The action does
    /// nothing while that actor holds no MONKEY.
    function burn(uint256 actorSeed, uint256 amountSeed) external {
        uint256 actor_ = actorSeed % actors.length;
        uint256 balance = monkey.balanceOf(actors[actor_]);
        if (balance == 0) return;
        uint256 amount = bound(amountSeed, 1, balance);
        vm.prank(actors[actor_]);
        monkey.burn(amount);
        burned[actor_] += amount;
    }

    /// @notice Returns the MONKEY that every actor has burned in all, in base units.
    function totalBurned() public view returns (uint256 total) {
        for (uint256 i; i < actors.length; ++i) {
            total += burned[i];
        }
    }

    /// @dev Moves time on by up to a day, releasing up to 144 periods' budgets.
    function warp(uint256 secondsSeed) external {
        vm.warp(block.timestamp + bound(secondsSeed, 0, 1 days));
    }

    /// @dev Rotates one call in three, so roots live long enough to claim.
    function rotate(uint256 keySeed, bool onOther) external {
        if (keySeed % 3 != 0) return;
        uint256 index = _index(onOther);
        uint256 next = bound(keySeed, FIRST_KEY + 20 * index, FIRST_KEY + 20 * index + 4);
        _govern(address(vaults[index]), abi.encodeCall(Vault.setSigner, (vm.addr(next), TEST_PQ_KEY)));
        signerKeys[index] = next;
    }

    function retire(bool onOther) external {
        Vault vault = vaults[_index(onOther)];
        if (vault.checkpointSigner() == address(0)) return;
        vm.prank(multisig);
        vault.retireSigner();
    }

    /// @dev Asks the timelock to move the minter to the other vault: refused while the vault it follows
    /// has a signer. A move lifts the next vault's newest entitlements to the last ones proven, as its
    /// carried log's would be.
    function move() external {
        Vault current = minter.vault();
        uint256 from = address(current) == address(vaults[0]) ? 0 : 1;
        uint256 to = 1 - from;
        address signer = current.checkpointSigner();
        if (signer != address(0)) {
            vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.SignerLive.selector, signer));
            vm.prank(address(governance));
            minter.setVault(vaults[to]);
            return;
        }
        _govern(address(minter), abi.encodeCall(MonkeyMinter.setVault, (vaults[to])));
        for (uint256 i; i < actors.length; ++i) {
            if (newest[from][i] > newest[to][i]) newest[to][i] = newest[from][i];
        }
        moves++;
    }

    function actorCount() external view returns (uint256) {
        return actors.length;
    }

    function actor(uint256 index) external view returns (address) {
        return actors[index];
    }

    /// @dev Posts `root` at `seq` on `vault`, extending its latest checkpoint, signed with `key`.
    function _sign(Vault vault, uint256 key, uint64 seq, bytes32 root) private {
        postNextCheckpoint(vault, seq, root, key);
    }

    /// @dev The vault the minter follows for `other` false, the other one for true.
    function _index(bool other) private view returns (uint256 index) {
        index = address(minter.vault()) == address(vaults[0]) ? 0 : 1;
        if (other) index = 1 - index;
    }

    /// @dev Each actor's entitlement leaf, in actor order.
    function _leaves(uint256[3] memory amounts) private view returns (bytes32[] memory keys, bytes32[] memory values) {
        keys = new bytes32[](actors.length);
        values = new bytes32[](actors.length);
        for (uint256 i; i < actors.length; ++i) {
            keys[i] = keccak256(abi.encodePacked(ENTITLEMENT_LEAF, actors[i]));
            values[i] = keccak256(abi.encode(amounts[i]));
        }
    }
}

contract MonkeyMinterInvariantTest is GovernanceTest {
    MonkeyMinter private minter;
    MonkeyToken private monkey;
    MonkeyMinterHandler private handler;

    function setUp() public {
        vm.warp(1_800_000_000);
        governance = _deployGovernance();
        Vault alpha = Vaults.deploy(
            new MockUSDC(),
            vm.addr(0x1234),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            checkpointTerms(),
            new address[](0)
        );
        Vault launch = Vaults.deploy(
            new MockUSDC(),
            vm.addr(0x1234 + 10),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            checkpointTerms(),
            new address[](0)
        );
        // A period's budget a thousandth of the most an entitlement grows by in a post, so claims often
        // wait for their periods to end.
        minter = new MonkeyMinter(governance, 1e21, block.timestamp);
        monkey = minter.monkey();
        _govern(address(minter), abi.encodeCall(MonkeyMinter.setVault, (alpha)));
        handler = new MonkeyMinterHandler(minter, [alpha, launch], governance);
        targetContract(address(handler));
        bytes4[] memory selectors = new bytes4[](8);
        selectors[0] = MonkeyMinterHandler.post.selector;
        selectors[1] = MonkeyMinterHandler.claim.selector;
        selectors[2] = MonkeyMinterHandler.claimNewest.selector;
        selectors[3] = MonkeyMinterHandler.rotate.selector;
        selectors[4] = MonkeyMinterHandler.retire.selector;
        selectors[5] = MonkeyMinterHandler.move.selector;
        selectors[6] = MonkeyMinterHandler.warp.selector;
        selectors[7] = MonkeyMinterHandler.burn.selector;
        targetSelector(FuzzSelector(address(handler), selectors));
    }

    /// @dev Across every move, nobody holds more than the highest entitlement any root proved for it,
    /// and the total minted is no more than the sum of those.
    function invariant_NothingMintsPastTheHighestProvenEntitlement() public view {
        uint256 minted;
        uint256 proven;
        for (uint256 i; i < handler.actorCount(); ++i) {
            address account = handler.actor(i);
            assertLe(minter.emissionsClaimed(account), handler.highestProven(i));
            minted += minter.emissionsClaimed(account);
            proven += handler.highestProven(i);
        }
        assertLe(monkey.totalSupply(), proven);
        assertEq(monkey.totalSupply() + handler.totalBurned(), minted);
    }

    /// @dev Across every move and burn, the minter's total is what it minted, within the emissions released by the
    /// block's time. A burn lowers the supply and does not change the minter's total.
    function invariant_NothingMintsPastTheReleased() public view {
        assertEq(minter.totalClaimed(), monkey.totalSupply() + handler.totalBurned());
        assertLe(minter.totalClaimed(), minter.released(block.timestamp));
    }

    /// @dev The one record is exactly what each account holds and has burned, whichever vault's root minted it.
    function invariant_TheRecordIsWhatEachAccountHolds() public view {
        for (uint256 i; i < handler.actorCount(); ++i) {
            address account = handler.actor(i);
            assertEq(monkey.balanceOf(account) + handler.burned(i), minter.emissionsClaimed(account));
        }
    }
}
