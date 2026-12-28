// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Vm} from "forge-std/Test.sol";

import {DepositInputs} from "../src/DepositInputs.sol";
import {Vault} from "../src/Vault.sol";
import {GovernanceTest} from "./helpers/GovernanceTest.sol";
import {checkpointTerms} from "./helpers/CheckpointSigning.sol";
import {Vaults} from "./helpers/Vaults.sol";
import {MockArbSys} from "./mocks/MockArbSys.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {MockWallet} from "./mocks/MockWallet.sol";

/// `DepositInputs`: the vault creates it at its CREATE nonce 3, after its checkpoint store, and records each deposit
/// there as it emits it, a trader's as `Deposited`, the house's as `HouseDeposited` and a booked surplus as
/// `SurplusBooked`, each with its fields as the vault's log carries them, at the Arbitrum block and time it was made, so
/// the n-th record is deposit id n - 1 and the count is always the vault's deposit count; a refused deposit records
/// nothing, and no one but the vault records.
contract DepositInputsTest is GovernanceTest {
    MockArbSys internal constant ARB = MockArbSys(address(0x64));

    MockUSDC internal usdc;
    Vault internal vault;
    DepositInputs internal deposits;
    address internal trader = makeAddr("trader");
    address internal funder = makeAddr("funder");

    uint256 private foldedCount;
    bytes32 private foldedHash;

    function setUp() public {
        vm.etch(address(ARB), address(new MockArbSys()).code);
        ARB.setBlockNumber(300_000_000);
        // Deployed just before the deposits, so its checkpoints are not yet stale.
        vm.warp(1_800_000_000 - 1 hours);
        governance = _deployGovernance();
        usdc = new MockUSDC();
        vault = Vaults.deploy(
            usdc,
            address(0x1234),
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
        deposits = vault.depositInputs();
        vm.recordLogs();
    }

    function test_theVaultCreatesItAtItsNonceThreeAfterItsStore() public view {
        assertEq(address(vault.checkpointStore()), vm.computeCreateAddress(address(vault), 2));
        assertEq(address(deposits), vm.computeCreateAddress(address(vault), 3));
        assertEq(deposits.vault(), address(vault));
        assertEq(deposits.inputCount(), 0);
    }

    /// Every entry point's deposit, a contract wallet's included, at blocks and times of their own, then a refused one.
    function test_everyDepositIsRecordedFromItsOwnLogWithItsId() public {
        uint256 min = vault.MIN_DEPOSIT();
        _at(300_000_010, 1_800_000_000);
        _fund(trader, 250e6);
        vm.prank(trader);
        vault.deposit(250e6);
        _fold();
        _at(300_000_011, 1_800_000_013);
        _fund(funder, min);
        vm.prank(funder);
        vault.depositFor(trader, min);
        _fold();
        _at(300_000_012, 1_800_000_020);
        uint256 max = vault.MAX_DEPOSIT();
        _fund(funder, max);
        vm.prank(funder);
        vault.depositToHouse(max);
        _fold();
        _at(300_000_013, 1_800_000_031);
        usdc.mint(address(vault), 12_345_678);
        vault.bookSurplus();
        _fold();
        MockWallet wallet = new MockWallet(trader);
        usdc.mint(address(wallet), min);
        _at(300_000_013, 1_800_000_031);
        wallet.fund(vault, min);
        _fold();
        assertEq(foldedCount, 5);
        assertEq(deposits.inputTimeAt(5), 1_800_000_031);
        // Short of allowance, a deposit is refused and records nothing.
        usdc.mint(trader, min);
        vm.prank(trader);
        vm.expectRevert();
        vault.deposit(min);
        _expectFolded();
    }

    function test_onlyTheVaultRecords() public {
        vm.expectRevert(DepositInputs.NotVault.selector);
        deposits.record(0, trader, trader, 250e6);
        vm.prank(address(vault.checkpointStore()));
        vm.expectRevert(DepositInputs.NotVault.selector);
        deposits.record(0, address(0), address(0), 250e6);
    }

    function _at(uint256 blockNumber, uint256 time) internal {
        ARB.setBlockNumber(blockNumber);
        vm.roll(block.number + 1);
        vm.warp(time);
    }

    function _fund(address account, uint256 amount) internal {
        usdc.mint(account, amount);
        vm.prank(account);
        usdc.approve(address(vault), amount);
    }

    /// @dev Extends the expected chain with the vault's recorded deposit logs, each at the current Arbitrum block and
    /// time, its fields its indexed topics then its data, as every deposit event declares its indexed fields first and
    /// all its fields static; then asserts the records reach it, in step with the vault's deposit count.
    function _fold() internal {
        Vm.Log[] memory logs = vm.getRecordedLogs();
        for (uint256 i = 0; i < logs.length; ++i) {
            bytes32 kind = logs[i].topics[0];
            if (
                logs[i].emitter != address(vault)
                    || (kind != Vault.Deposited.selector
                        && kind != Vault.HouseDeposited.selector
                        && kind != Vault.SurplusBooked.selector)
            ) continue;
            assertEq(uint256(logs[i].topics[1]), foldedCount, "the n-th record is deposit id n - 1");
            bytes memory fields;
            for (uint256 t = 1; t < logs[i].topics.length; ++t) {
                fields = bytes.concat(fields, logs[i].topics[t]);
            }
            fields = bytes.concat(fields, logs[i].data);
            bytes32 record = keccak256(abi.encodePacked(kind, ARB.arbBlockNumber(), block.timestamp, fields));
            foldedHash = keccak256(abi.encodePacked(foldedHash, record));
            ++foldedCount;
            assertEq(deposits.inputTimeAt(foldedCount), block.timestamp);
        }
        vm.recordLogs();
        _expectFolded();
    }

    function _expectFolded() internal view {
        assertEq(deposits.inputCount(), foldedCount, "nothing but the deposits");
        assertEq(deposits.inputCount(), vault.depositCount(), "in step with the vault's ids");
        assertEq(deposits.inputHashAt(foldedCount), foldedHash);
    }
}
