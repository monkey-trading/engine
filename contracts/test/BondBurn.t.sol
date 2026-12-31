// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";
import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";

import {BondBurn} from "../src/BondBurn.sol";
import {MonkeyToken} from "../src/MonkeyToken.sol";

/// Calls the library's internal functions, as a dispute contract does.
contract BondBurnHarness {
    function check(uint16 bps) external pure returns (uint16) {
        return BondBurn.check(bps);
    }

    function burn(IERC20 token, address member, uint256 slashed, uint16 bps) external returns (uint256) {
        return BondBurn.burn(token, member, slashed, bps);
    }
}

/// The burn of a share of a slashed self-bond. The share runs from 1 to 9,999 basis points. The burned amount is
/// rounded up and burned with MONKEY's own burn, which lowers the total supply. The rest is returned for the prover.
contract BondBurnTest is Test {
    BondBurnHarness internal harness = new BondBurnHarness();
    /// The real token, which this test deployed and so may mint.
    MonkeyToken internal token = new MonkeyToken(type(uint128).max);
    address internal member = makeAddr("member");

    function test_theShareRunsFromOneBasisPointToOneShortOfTheWhole() public {
        assertEq(harness.check(1), 1);
        assertEq(harness.check(5_000), 5_000);
        assertEq(harness.check(9_999), 9_999);
        vm.expectRevert(abi.encodeWithSelector(BondBurn.InvalidBondBurn.selector, 0));
        harness.check(0);
        vm.expectRevert(abi.encodeWithSelector(BondBurn.InvalidBondBurn.selector, 10_000));
        harness.check(10_000);
        vm.expectRevert(abi.encodeWithSelector(BondBurn.InvalidBondBurn.selector, type(uint16).max));
        harness.check(type(uint16).max);
    }

    function test_halfABondIsBurnedAndTheRestReturned() public {
        token.mint(address(harness), 1_000e18);
        // The token's `burn` logs a transfer to the zero address. It also lowers the total supply.
        vm.expectEmit(address(token));
        emit IERC20.Transfer(address(harness), address(0), 500e18);
        vm.expectEmit(address(harness));
        emit BondBurn.BondBurned(member, 500e18);
        assertEq(harness.burn(token, member, 1_000e18, 5_000), 500e18);
        assertEq(token.totalSupply(), 500e18, "half burned");
        assertEq(token.balanceOf(address(harness)), 500e18, "half left for the prover");
    }

    function test_theBurnRoundsUpSoTheMemberNeverKeepsMore() public {
        token.mint(address(harness), 3);
        assertEq(harness.burn(token, member, 3, 5_000), 1, "two of three base units burned");
        assertEq(token.totalSupply(), 1);
        assertEq(harness.burn(token, member, 1, 1), 0, "one base unit at the least share is burned whole");
        assertEq(token.totalSupply(), 0);
    }

    function test_nothingSlashedBurnsNothing() public {
        vm.recordLogs();
        assertEq(harness.burn(token, member, 0, 5_000), 0);
        assertEq(vm.getRecordedLogs().length, 0, "no transfer and no burn event");
    }

    /// @notice The burn and the rest always add up to what was slashed, and the burn is the share rounded up.
    function testFuzz_theBurnAndTheRestMakeUpTheSlash(uint256 slashed, uint16 bps) public {
        slashed = bound(slashed, 0, 1e30);
        bps = uint16(bound(bps, 1, 9_999));
        token.mint(address(harness), slashed);
        uint256 rest = harness.burn(token, member, slashed, bps);
        uint256 burned = slashed - token.totalSupply();
        assertEq(token.balanceOf(address(harness)), rest, "the rest left for the prover");
        assertEq(burned + rest, slashed);
        assertGe(burned * 10_000, slashed * bps, "at least the share burned");
        assertLt(burned * 10_000, slashed * bps + 10_000, "rounded up by less than one base unit");
    }
}
