// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {GovernanceTest} from "./helpers/GovernanceTest.sol";
import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {IERC20Errors} from "@openzeppelin-contracts/interfaces/draft-IERC6093.sol";
import {TimelockController} from "@openzeppelin-contracts/governance/TimelockController.sol";

import {MonkeyMinter} from "../src/MonkeyMinter.sol";
import {MonkeyToken} from "../src/MonkeyToken.sol";
import {Vault} from "../src/Vault.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {
    CHALLENGE_WINDOW,
    checkpointTerms,
    nextCheckpoint,
    pastWindow,
    signCheckpoint
} from "./helpers/CheckpointSigning.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {Vaults} from "./helpers/Vaults.sol";

/// A contract under the timelock that is no vault: it answers `governance()` but not `checkpointSigner()`.
contract GovernedOnly {
    TimelockController public immutable governance;

    constructor(TimelockController governance_) {
        governance = governance_;
    }
}

/// MONKEY claims through the minter against the posted checkpoint roots of the vault it follows, and
/// the timelock's moves of that vault. `crates/core/tests/fixtures/emissions.json` holds entitlement
/// proofs the engine produced; `emissions_fixture.rs` checks them on the Rust side.
contract MonkeyMinterTest is GovernanceTest {
    uint256 private constant KEY = 0x1234;
    uint256 private constant BUDGET = 1_000_000;
    /// 2027-01-01T00:00:00Z, the deployment's emissions start.
    uint256 private constant START = 1_798_761_600;
    uint8 private constant ENTITLEMENT_LEAF = 8;

    Vault private vault;
    MonkeyMinter private minter;
    MonkeyToken private monkey;
    string private fixture;

    struct Claim {
        uint64 seq;
        bytes32 root;
        address account;
        uint256 entitled;
        bytes32[] siblings;
    }

    function setUp() public {
        // Past the schedule's last budget, so these tests claim against the whole of it; the bound's
        // growth over time is `MonkeyMinterReleased.t.sol`'s.
        vm.warp(START + 128 * 26_280 * 600);
        governance = _deployGovernance();
        vault = Vaults.deploy(
            IERC20(address(1)),
            vm.addr(KEY),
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
        minter = new MonkeyMinter(governance, BUDGET, START);
        monkey = minter.monkey();
        _govern(address(minter), abi.encodeCall(MonkeyMinter.setVault, (vault)));
        fixture = vm.readFile(string.concat(vm.projectRoot(), "/../crates/core/tests/fixtures/emissions.json"));
    }

    function testTheMinterIsTheOnlyMinterUpToTheNominalSupply() public {
        assertEq(monkey.minter(), address(minter));
        assertEq(monkey.cap(), 2 * 26_280 * BUDGET);
        assertEq(monkey.decimals(), 18);
        assertEq(monkey.symbol(), "MONKEY");
        assertEq(monkey.totalSupply(), 0);
        vm.expectRevert(abi.encodeWithSelector(MonkeyToken.NotMinter.selector, address(this)));
        monkey.mint(address(this), 1);
        vm.expectRevert(abi.encodeWithSelector(MonkeyToken.NotMinter.selector, address(vault)));
        vm.prank(address(vault));
        monkey.mint(address(this), 1);
    }

    /// A holder burns its own MONKEY, which lowers the total supply and logs a transfer to the zero address. No holder
    /// can burn more than it holds.
    function testAHolderBurnsItsOwnMonkey() public {
        address holder = makeAddr("holder");
        vm.prank(address(minter));
        monkey.mint(holder, 10);
        vm.expectEmit(address(monkey));
        emit IERC20.Transfer(holder, address(0), 4);
        vm.prank(holder);
        monkey.burn(4);
        assertEq(monkey.balanceOf(holder), 6);
        assertEq(monkey.totalSupply(), 6);
        vm.expectRevert(abi.encodeWithSelector(IERC20Errors.ERC20InsufficientBalance.selector, holder, 6, 7));
        vm.prank(holder);
        monkey.burn(7);
        vm.expectRevert(abi.encodeWithSelector(IERC20Errors.ERC20InsufficientBalance.selector, address(this), 0, 1));
        monkey.burn(1);
    }

    function testRefusesAZeroBudget() public {
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.InvalidPeriodBudget.selector, 0));
        new MonkeyMinter(governance, 0, START);
    }

    function testRefusesABudgetPastTheEngineRange() public {
        uint256 max = minter.MAX_PERIOD_BUDGET();
        assertEq(max, type(uint128).max / (2 * 26_280));
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.InvalidPeriodBudget.selector, max + 1));
        new MonkeyMinter(governance, max + 1, START);
    }

    function testAcceptsTheLargestBudgetTheEngineRangeAllows() public {
        uint256 max = minter.MAX_PERIOD_BUDGET();
        assertEq(new MonkeyMinter(governance, max, START).monkey().cap(), 2 * 26_280 * max);
    }

    function testRefusesATimelockWithNoCode() public {
        vm.expectRevert(MonkeyMinter.InvalidGovernance.selector);
        new MonkeyMinter(TimelockController(payable(multisig)), BUDGET, START);
    }

    function testRefusesATimelockWithNoDelay() public {
        address[] memory roles = new address[](0);
        TimelockController zeroDelay = new TimelockController(0, roles, roles, address(0));
        vm.expectRevert(MonkeyMinter.InvalidGovernance.selector);
        new MonkeyMinter(zeroDelay, BUDGET, START);
    }

    function testOnlyTheTimelockNamesAVaultOfItsOwn() public {
        MonkeyMinter fresh = new MonkeyMinter(governance, BUDGET, START);
        vm.expectRevert(MonkeyMinter.UnauthorizedGovernance.selector);
        fresh.setVault(vault);
        vm.expectRevert(MonkeyMinter.UnauthorizedGovernance.selector);
        vm.prank(multisig);
        fresh.setVault(vault);
        vm.expectRevert(MonkeyMinter.InvalidVault.selector);
        vm.prank(address(governance));
        fresh.setVault(Vault(makeAddr("no code")));
        // A vault under another timelock, which this one could never move the minter off.
        TimelockController other = _deployGovernance();
        Vault foreign = Vaults.deploy(
            IERC20(address(1)),
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            other,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            checkpointTerms(),
            new address[](0)
        );
        vm.expectRevert(MonkeyMinter.InvalidVault.selector);
        vm.prank(address(governance));
        fresh.setVault(foreign);
        // Contracts that answer neither, or `governance()` alone, so no later move could read their signer.
        vm.expectRevert();
        vm.prank(address(governance));
        fresh.setVault(Vault(address(monkey)));
        Vault governedOnly = Vault(address(new GovernedOnly(governance)));
        vm.expectRevert();
        vm.prank(address(governance));
        fresh.setVault(governedOnly);
        assertEq(address(fresh.vault()), address(0));

        vm.expectEmit(address(fresh));
        emit MonkeyMinter.VaultSet(address(0), address(vault));
        vm.prank(address(governance));
        fresh.setVault(vault);
        assertEq(address(fresh.vault()), address(vault));
    }

    function testNothingMintsBeforeTheTimelockNamesAVault() public {
        MonkeyMinter fresh = new MonkeyMinter(governance, BUDGET, START);
        post(1, leaf(address(this), 5), false, 0, 0);
        vm.expectRevert(MonkeyMinter.VaultNotSet.selector);
        fresh.claimEmissions(address(this), 5, 1, new bytes32[](0));
    }

    function testTheVaultMovesOnlyOnceItsSignerIsRetired() public {
        Vault next = Vaults.deploy(
            IERC20(address(1)),
            vm.addr(KEY + 1),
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
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.SignerLive.selector, vm.addr(KEY)));
        vm.prank(address(governance));
        minter.setVault(next);

        // A rotation leaves a live signer, which still refuses the move.
        vm.prank(address(governance));
        vault.setSigner(vm.addr(KEY + 2), TEST_PQ_KEY);
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.SignerLive.selector, vm.addr(KEY + 2)));
        vm.prank(address(governance));
        minter.setVault(next);

        vm.prank(multisig);
        vault.retireSigner();
        vm.expectEmit(address(minter));
        emit MonkeyMinter.VaultSet(address(vault), address(next));
        vm.prank(address(governance));
        minter.setVault(next);
        assertEq(address(minter.vault()), address(next));

        // And back, once the new vault's signer is retired too.
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.SignerLive.selector, vm.addr(KEY + 1)));
        vm.prank(address(governance));
        minter.setVault(vault);
        vm.prank(multisig);
        next.retireSigner();
        vm.prank(address(governance));
        minter.setVault(vault);
        assertEq(address(minter.vault()), address(vault));
    }

    function testEngineProofMintsOnceToTheAccountWhoeverRelays() public {
        Claim memory first = load(".first");
        post(first.seq, first.root, false, 0, 0);
        address relayer = makeAddr("relayer");
        vm.expectEmit(address(minter));
        emit MonkeyMinter.EmissionsClaimed(first.account, first.entitled, first.entitled, first.seq);
        vm.prank(relayer);
        assertEq(minter.claimEmissions(first.account, first.entitled, first.seq, first.siblings), first.entitled);
        assertEq(monkey.balanceOf(first.account), first.entitled);
        assertEq(monkey.balanceOf(relayer), 0);
        assertEq(minter.emissionsClaimed(first.account), first.entitled);

        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.NothingToClaim.selector, first.entitled, first.entitled));
        minter.claimEmissions(first.account, first.entitled, first.seq, first.siblings);
        assertEq(monkey.totalSupply(), first.entitled);

        Claim memory other = load(".other");
        minter.claimEmissions(other.account, other.entitled, other.seq, other.siblings);
        assertEq(monkey.balanceOf(other.account), other.entitled);
    }

    /// The minter proves against the vault's `claimRoot`, which waits for the checkpoint's challenge window.
    function testAClaimWaitsForItsCheckpointsChallengeWindow() public {
        Claim memory first = load(".first");
        CheckpointStore.Checkpoint memory checkpoint = nextCheckpoint(vault, first.seq, first.root);
        vault.checkpointStore().postCheckpoint(checkpoint, signCheckpoint(address(vault), checkpoint, KEY), "");
        uint256 payableFrom = block.timestamp + CHALLENGE_WINDOW;
        bytes memory open = abi.encodeWithSelector(Vault.ChallengeWindowOpen.selector, first.seq, payableFrom);
        vm.expectRevert(open);
        minter.claimEmissions(first.account, first.entitled, first.seq, first.siblings);
        vm.warp(payableFrom - 1);
        vm.expectRevert(open);
        minter.claimEmissions(first.account, first.entitled, first.seq, first.siblings);
        vm.warp(payableFrom);
        assertEq(minter.claimEmissions(first.account, first.entitled, first.seq, first.siblings), first.entitled);
    }

    function testALargerEntitlementMintsOnlyTheIncrement() public {
        Claim memory first = load(".first");
        Claim memory later = load(".later");
        assertEq(later.account, first.account);
        assertGt(later.entitled, first.entitled);
        post(first.seq, first.root, false, 0, 0);
        minter.claimEmissions(first.account, first.entitled, first.seq, first.siblings);
        post(later.seq, later.root, true, first.seq, first.root);

        // The earlier proof still checks against its root, and has nothing left to pay.
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.NothingToClaim.selector, first.entitled, first.entitled));
        minter.claimEmissions(first.account, first.entitled, first.seq, first.siblings);
        assertEq(
            minter.claimEmissions(later.account, later.entitled, later.seq, later.siblings),
            later.entitled - first.entitled
        );
        assertEq(monkey.balanceOf(first.account), later.entitled);
    }

    function testUnclaimedEntitlementStaysClaimableAcrossLaterRoots() public {
        Claim memory first = load(".first");
        Claim memory later = load(".later");
        post(first.seq, first.root, false, 0, 0);
        post(later.seq, later.root, true, first.seq, first.root);
        assertEq(minter.claimEmissions(later.account, later.entitled, later.seq, later.siblings), later.entitled);
    }

    function testRefusesEveryAlteredProof() public {
        Claim memory first = load(".first");
        Claim memory other = load(".other");
        post(first.seq, first.root, false, 0, 0);
        vm.expectRevert(MonkeyMinter.InvalidEntitlementProof.selector);
        minter.claimEmissions(first.account, first.entitled + 1, first.seq, first.siblings);
        vm.expectRevert(MonkeyMinter.InvalidEntitlementProof.selector);
        minter.claimEmissions(other.account, first.entitled, first.seq, first.siblings);
        bytes32[] memory tampered = first.siblings;
        tampered[tampered.length - 1] ^= bytes32(uint256(1));
        vm.expectRevert(MonkeyMinter.InvalidEntitlementProof.selector);
        minter.claimEmissions(first.account, first.entitled, first.seq, tampered);
        bytes32[] memory shorter = new bytes32[](first.siblings.length - 1);
        vm.expectRevert(MonkeyMinter.InvalidEntitlementProof.selector);
        minter.claimEmissions(first.account, first.entitled, first.seq, shorter);
        assertEq(monkey.totalSupply(), 0);
    }

    function testRefusesClaimsBeforeAnyCheckpoint() public {
        Claim memory first = load(".first");
        vm.expectRevert(Vault.UnknownCheckpoint.selector);
        minter.claimEmissions(first.account, first.entitled, first.seq, first.siblings);
    }

    function testFuzzSingleLeafTreeClaimsUpToTheWholeSchedule(address account, uint256 entitled) public {
        vm.assume(account != address(0));
        entitled = bound(entitled, 1, minter.released(block.timestamp));
        post(1, leaf(account, entitled), false, 0, 0);
        minter.claimEmissions(account, entitled, 1, new bytes32[](0));
        assertEq(monkey.balanceOf(account), entitled);
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.NothingToClaim.selector, entitled, entitled));
        minter.claimEmissions(account, entitled, 1, new bytes32[](0));
    }

    function testAnEntitlementPastTheCapMintsNothing() public {
        address account = makeAddr("account");
        uint256 cap = monkey.cap();
        uint256 released = minter.released(block.timestamp);
        assertLt(released, cap, "the whole schedule rounds below the cap");
        post(1, leaf(account, cap + 1), false, 0, 0);
        vm.expectRevert(abi.encodeWithSelector(MonkeyMinter.PastReleased.selector, cap + 1, 0, released));
        minter.claimEmissions(account, cap + 1, 1, new bytes32[](0));
        assertEq(minter.emissionsClaimed(account), 0);
    }

    function testTwoLeafTreeTakesEachSideByTheKeyBit() public {
        // Two accounts whose keys part at the first bit sit directly under the root.
        address left = makeAddr("left");
        address right = makeAddr("right");
        for (uint256 i; uint256(key(left)) >> 255 != 0; ++i) {
            left = makeAddr(vm.toString(i));
        }
        for (uint256 i; uint256(key(right)) >> 255 != 1; ++i) {
            right = makeAddr(vm.toString(i));
        }
        bytes32 leftLeaf = leaf(left, 5);
        bytes32 rightLeaf = leaf(right, 7);
        post(1, keccak256(abi.encodePacked(bytes1(0x01), leftLeaf, rightLeaf)), false, 0, 0);
        bytes32[] memory proof = new bytes32[](1);
        proof[0] = leftLeaf;
        vm.expectRevert(MonkeyMinter.InvalidEntitlementProof.selector);
        minter.claimEmissions(left, 5, 1, proof);
        proof[0] = rightLeaf;
        minter.claimEmissions(left, 5, 1, proof);
        proof[0] = leftLeaf;
        minter.claimEmissions(right, 7, 1, proof);
        assertEq(monkey.balanceOf(left), 5);
        assertEq(monkey.balanceOf(right), 7);
        vm.expectRevert(MonkeyMinter.InvalidEntitlementProof.selector);
        minter.claimEmissions(right, 8, 1, new bytes32[](257));
    }

    function load(string memory at) private view returns (Claim memory claim) {
        claim.seq = uint64(vm.parseJsonUint(fixture, string.concat(at, ".seq")));
        claim.root = vm.parseJsonBytes32(fixture, string.concat(at, ".root"));
        claim.account = vm.parseJsonAddress(fixture, string.concat(at, ".account"));
        claim.entitled = vm.parseJsonUint(fixture, string.concat(at, ".entitled"));
        claim.siblings = vm.parseJsonBytes32Array(fixture, string.concat(at, ".siblings"));
    }

    function key(address account) private pure returns (bytes32) {
        return keccak256(abi.encodePacked(ENTITLEMENT_LEAF, account));
    }

    function leaf(address account, uint256 entitled) private pure returns (bytes32) {
        return keccak256(abi.encodePacked(bytes1(0x00), key(account), keccak256(abi.encode(entitled))));
    }

    /// @dev Posts checkpoint `seq` with `root` over the parent named, and moves past its challenge window.
    function post(uint64 seq, bytes32 root, bool hasParent, uint64 parentSeq, bytes32 parentRoot) private {
        CheckpointStore.Checkpoint memory checkpoint = nextCheckpoint(vault, seq, root);
        (checkpoint.hasParent, checkpoint.parentSeq, checkpoint.parentRoot) = (hasParent, parentSeq, parentRoot);
        vault.checkpointStore().postCheckpoint(checkpoint, signCheckpoint(address(vault), checkpoint, KEY), "");
        pastWindow();
    }
}
