// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";
import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {TimelockController} from "@openzeppelin-contracts/governance/TimelockController.sol";

import {Vault} from "../src/Vault.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {checkpointTerms, nextCheckpoint, pastWindow, signCheckpoint} from "./helpers/CheckpointSigning.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {Vaults} from "./helpers/Vaults.sol";

/// USDC distribution claims against posted checkpoint roots, as the engine's staking dev scenario
/// also exercises end to end.
contract DistributionsTest is Test {
    uint256 private constant KEY = 0x1234;
    uint8 private constant DISTRIBUTION_LEAF = 13;

    MockUSDC private usdc;
    Vault private vault;

    function setUp() public {
        usdc = new MockUSDC();
        address[] memory proposers = new address[](1);
        proposers[0] = vm.addr(KEY);
        address[] memory executors = new address[](1);
        TimelockController governance = new TimelockController(2 days, proposers, executors, address(0));
        vault = Vaults.deploy(
            usdc,
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            proposers[0],
            365 days,
            30 days,
            365 days,
            checkpointTerms(),
            new address[](0)
        );
    }

    function test_AProofPaysUsdcOnceToTheAccountWhoeverRelays() public {
        address account = makeAddr("account");
        uint256 entitled = 250 * 1e6;
        usdc.mint(address(vault), entitled);
        post(1, leaf(account, entitled), false, 0, 0);

        address relayer = makeAddr("relayer");
        vm.expectEmit(address(vault));
        emit Vault.DistributionClaimed(account, entitled, entitled, 1);
        vm.prank(relayer);
        assertEq(vault.claimDistribution(account, entitled, 1, new bytes32[](0)), entitled);
        assertEq(usdc.balanceOf(account), entitled);
        assertEq(usdc.balanceOf(relayer), 0);
        assertEq(vault.distributionsClaimed(account), entitled);
        assertEq(vault.distributionsPaid(), entitled);

        vm.expectRevert(abi.encodeWithSelector(Vault.NothingToClaim.selector, entitled, entitled));
        vault.claimDistribution(account, entitled, 1, new bytes32[](0));
        assertEq(usdc.balanceOf(address(vault)), 0);
    }

    function test_WithdrawalPauseBlocksDistributionWithoutChangingClaimsAndDepositsStayIndependent() public {
        address account = makeAddr("paused claimant");
        uint256 entitled = 250 * 1e6;
        usdc.mint(address(vault), entitled);
        post(1, leaf(account, entitled), false, 0, 0);
        setPauses(false, true);

        vm.expectRevert(Vault.WithdrawalsPaused.selector);
        vault.claimDistribution(account, entitled, 1, new bytes32[](0));
        assertEq(usdc.balanceOf(address(vault)), entitled);
        assertEq(usdc.balanceOf(account), 0);
        assertEq(vault.distributionsClaimed(account), 0);
        assertEq(vault.distributionsPaid(), 0);
        assertEq(vault.totalWithdrawn(), 0);

        uint256 deposit = 10 * 1e6;
        usdc.mint(account, deposit);
        vm.startPrank(account);
        usdc.approve(address(vault), deposit);
        vault.deposit(deposit);
        vm.stopPrank();
        assertEq(vault.totalDeposited(), deposit);
        assertEq(usdc.balanceOf(address(vault)), entitled + deposit);

        setPauses(true, false);
        assertEq(vault.claimDistribution(account, entitled, 1, new bytes32[](0)), entitled);
        assertEq(usdc.balanceOf(account), entitled);
        assertEq(usdc.balanceOf(address(vault)), deposit);
        assertEq(vault.distributionsClaimed(account), entitled);
        assertEq(vault.distributionsPaid(), entitled);
        assertEq(vault.totalWithdrawn(), 0);
    }

    function test_BookSurplusCountsDistributionPaymentsAsHeldAndBooksATransferSmallerThanThem() public {
        address account = makeAddr("account");
        uint256 entitled = 50 * 1e6;
        usdc.mint(address(this), 100 * 1e6);
        usdc.approve(address(vault), 100 * 1e6);
        vault.depositToHouse(100 * 1e6);
        post(1, leaf(account, entitled), false, 0, 0);
        vault.claimDistribution(account, entitled, 1, new bytes32[](0));
        assertEq(usdc.balanceOf(address(vault)), 50 * 1e6);

        vm.expectRevert(abi.encodeWithSelector(Vault.NoSurplus.selector, 0));
        vault.bookSurplus();

        usdc.mint(address(vault), 20 * 1e6);
        vm.expectEmit(address(vault));
        emit Vault.SurplusBooked(1, 20 * 1e6);
        assertEq(vault.bookSurplus(), 1);
        assertEq(vault.totalDeposited(), 120 * 1e6);
        assertEq(usdc.balanceOf(address(vault)) + vault.distributionsPaid(), vault.totalDeposited());
        vm.expectRevert(abi.encodeWithSelector(Vault.NoSurplus.selector, 0));
        vault.bookSurplus();
    }

    function testFuzz_BookSurplusBooksExactlyTheTransferAfterDistributionClaims(uint256 entitled, uint256 transfer)
        public
    {
        uint256 funded = 1e9 * 1e6;
        entitled = bound(entitled, 1, funded);
        transfer = bound(transfer, vault.MIN_DEPOSIT(), vault.MAX_DEPOSIT());
        address account = makeAddr("account");
        usdc.mint(address(this), funded);
        usdc.approve(address(vault), funded);
        vault.depositToHouse(funded);
        post(1, leaf(account, entitled), false, 0, 0);
        vault.claimDistribution(account, entitled, 1, new bytes32[](0));
        vm.expectRevert(abi.encodeWithSelector(Vault.NoSurplus.selector, 0));
        vault.bookSurplus();

        usdc.mint(address(vault), transfer);
        vault.bookSurplus();
        assertEq(vault.totalDeposited(), funded + transfer);
    }

    function setPauses(bool deposits, bool withdrawals) private {
        TimelockController governance = vault.governance();
        bytes memory data = abi.encodeCall(Vault.setPauses, (deposits, withdrawals));
        bytes32 salt = keccak256(data);
        uint256 delay = governance.getMinDelay();
        vm.prank(vm.addr(KEY));
        governance.schedule(address(vault), 0, data, bytes32(0), salt, delay);
        vm.warp(block.timestamp + delay);
        governance.execute(address(vault), 0, data, bytes32(0), salt);
    }

    // The vault's balance-delta check needs the payee's balance to move by exactly the paid amount, so
    // the payee cannot be the vault, the token, or any other contract or precompile the test uses.
    function assumePaidExactly(address account) private view {
        vm.assume(account != address(0));
        vm.assume(account != address(vault) && account != address(usdc) && account != address(vault.governance()));
        vm.assume(account != address(this) && account != address(vm));
        assumeNotPrecompile(account);
    }

    function test_AClaimPaidToTheVaultItselfIsRefused() public {
        // Counterexample from main's CI: the fuzzer picked an address this test deploys a contract at.
        address account = address(vault);
        usdc.mint(address(vault), 11358);
        post(1, leaf(account, 11358), false, 0, 0);
        vm.expectRevert(Vault.InexactWithdrawalTransfer.selector);
        vault.claimDistribution(account, 11358, 1, new bytes32[](0));
    }

    function testFuzz_SingleLeafTreeClaimsUpToTheBalance(address account, uint256 entitled) public {
        assumePaidExactly(account);
        entitled = bound(entitled, 1, 1e15);
        usdc.mint(address(vault), entitled);
        post(1, leaf(account, entitled), false, 0, 0);
        vault.claimDistribution(account, entitled, 1, new bytes32[](0));
        assertEq(usdc.balanceOf(account), entitled);
        vm.expectRevert(abi.encodeWithSelector(Vault.NothingToClaim.selector, entitled, entitled));
        vault.claimDistribution(account, entitled, 1, new bytes32[](0));
    }

    function test_AClaimedOlderRootPaysNothingAndTheNewerOnePaysTheIncrement() public {
        address account = makeAddr("account");
        usdc.mint(address(vault), 250);
        post(1, leaf(account, 100), false, 0, 0);
        vault.claimDistribution(account, 100, 1, new bytes32[](0));
        post(2, leaf(account, 250), true, 1, leaf(account, 100));

        vm.expectRevert(abi.encodeWithSelector(Vault.NothingToClaim.selector, 100, 100));
        vault.claimDistribution(account, 100, 1, new bytes32[](0));
        vm.expectEmit(address(vault));
        emit Vault.DistributionClaimed(account, 150, 250, 2);
        assertEq(vault.claimDistribution(account, 250, 2, new bytes32[](0)), 150);
        assertEq(usdc.balanceOf(account), 250);
        assertEq(vault.distributionsPaid(), 250);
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
        usdc.mint(address(vault), 12);
        bytes32 leftLeaf = leaf(left, 5);
        bytes32 rightLeaf = leaf(right, 7);
        post(1, keccak256(abi.encodePacked(bytes1(0x01), leftLeaf, rightLeaf)), false, 0, 0);
        bytes32[] memory proof = new bytes32[](1);
        proof[0] = leftLeaf;
        vm.expectRevert(Vault.InvalidEntitlementProof.selector);
        vault.claimDistribution(left, 5, 1, proof);
        proof[0] = rightLeaf;
        vault.claimDistribution(left, 5, 1, proof);
        proof[0] = leftLeaf;
        vault.claimDistribution(right, 7, 1, proof);
        assertEq(usdc.balanceOf(left), 5);
        assertEq(usdc.balanceOf(right), 7);
        assertEq(vault.distributionsPaid(), 12);
    }

    function testRefusesEveryAlteredProofAndClaimsBeforeAnyCheckpoint() public {
        address account = makeAddr("account");
        vm.expectRevert(Vault.UnknownCheckpoint.selector);
        vault.claimDistribution(account, 100, 1, new bytes32[](0));
        post(1, leaf(account, 100), false, 0, 0);
        vm.expectRevert(Vault.InvalidEntitlementProof.selector);
        vault.claimDistribution(account, 101, 1, new bytes32[](0));
        bytes32[] memory tampered = new bytes32[](1);
        tampered[0] = bytes32(uint256(1));
        vm.expectRevert(Vault.InvalidEntitlementProof.selector);
        vault.claimDistribution(account, 100, 1, tampered);
        assertEq(usdc.balanceOf(account), 0);
    }

    function key(address account) private pure returns (bytes32) {
        return keccak256(abi.encodePacked(DISTRIBUTION_LEAF, account));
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
