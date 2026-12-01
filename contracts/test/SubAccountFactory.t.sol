// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Clones} from "@openzeppelin-contracts/proxy/Clones.sol";
import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";

import {SubAccount} from "../src/SubAccount.sol";
import {SubAccountFactory} from "../src/SubAccountFactory.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {SubAccountDerivation} from "./helpers/SubAccountDerivation.sol";

/// Sub-accounts deployed by the factory at the engine's derived address, and their sweeps to the owner.
contract SubAccountFactoryTest is SubAccountDerivation {
    SubAccountFactory private factory;
    MockUSDC private usdc;
    address private owner = makeAddr("owner");
    address private stranger = makeAddr("stranger");

    function setUp() public {
        factory = new SubAccountFactory();
        usdc = new MockUSDC();
    }

    function testDeployLandsAtTheDerivedAddressWithItsOwner() public {
        address expected = _create2(address(factory), _salt(owner, 3), keccak256(_cloneInitCode(_implementation())));
        assertEq(factory.subAccountAddress(owner, 3), expected);
        assertEq(expected.code.length, 0);

        vm.expectEmit(address(factory));
        emit SubAccountFactory.SubAccountDeployed(owner, 3, expected);
        vm.prank(owner);
        address account = factory.deploy(owner, 3);

        // OpenZeppelin's `cloneDeterministic` landed at the address of the engine's init code hash, so it
        // deployed exactly that init code.
        assertEq(account, expected);
        assertEq(SubAccount(account).owner(), owner);
        // The EIP-1167 minimal proxy's runtime code, delegating to the implementation.
        assertEq(account.code, abi.encodePacked(hex"363d3d373d3d3d363d73", _implementation(), CLONE_SUFFIX));
    }

    function testASecondDeployReturnsTheSameAccountAndEmitsNothing() public {
        address account = factory.deploy(owner, 0);

        vm.recordLogs();
        assertEq(factory.deploy(owner, 0), account);
        vm.prank(stranger);
        assertEq(factory.deploy(owner, 0), account);
        assertEq(vm.getRecordedLogs().length, 0);
        assertEq(SubAccount(account).owner(), owner);
    }

    function testADeployFromAnyoneGivesTheOwnerTheSameAccount() public {
        vm.prank(stranger);
        address frontRun = factory.deploy(owner, 1);
        assertEq(SubAccount(frontRun).owner(), owner);

        vm.recordLogs();
        vm.prank(owner);
        assertEq(factory.deploy(owner, 1), frontRun);
        assertEq(vm.getRecordedLogs().length, 0);
        assertEq(SubAccount(frontRun).owner(), owner);
        // Another index or another owner is another account.
        assertTrue(factory.deploy(owner, 2) != frontRun);
        assertTrue(factory.deploy(stranger, 1) != frontRun);
    }

    function testRefusesAZeroOwner() public {
        vm.expectRevert(SubAccountFactory.ZeroOwner.selector);
        factory.deploy(address(0), 0);
    }

    function testInitializeSetsTheOwnerOnceAndNeverZero() public {
        // A clone of the implementation outside the factory, which nothing has initialised.
        SubAccount loose = SubAccount(Clones.clone(_implementation()));
        assertEq(loose.owner(), address(0));
        vm.expectRevert(SubAccount.ZeroOwner.selector);
        loose.initialize(address(0));
        loose.initialize(owner);
        assertEq(loose.owner(), owner);
        vm.expectRevert(SubAccount.AlreadyInitialized.selector);
        vm.prank(owner);
        loose.initialize(stranger);
        assertEq(loose.owner(), owner);
    }

    function testInitializeRefusesADeployedCloneAndTheImplementation() public {
        SubAccount account = SubAccount(factory.deploy(owner, 0));
        vm.expectRevert(SubAccount.AlreadyInitialized.selector);
        vm.prank(stranger);
        account.initialize(stranger);
        vm.expectRevert(SubAccount.AlreadyInitialized.selector);
        vm.prank(address(factory));
        account.initialize(stranger);
        assertEq(account.owner(), owner);

        SubAccount implementation = SubAccount(_implementation());
        assertEq(implementation.owner(), address(implementation));
        vm.expectRevert(SubAccount.AlreadyInitialized.selector);
        vm.prank(stranger);
        implementation.initialize(stranger);
        vm.expectRevert(SubAccount.AlreadyInitialized.selector);
        vm.prank(address(factory));
        implementation.initialize(stranger);
        assertEq(implementation.owner(), address(implementation));
    }

    function testAnyoneSweepsTheWholeBalanceToTheOwner() public {
        address account = factory.deploy(owner, 0);
        usdc.mint(account, 1_234_567_890);

        vm.expectEmit(address(account));
        emit SubAccount.Swept(address(usdc), owner, 1_234_567_890);
        vm.prank(stranger);
        assertEq(SubAccount(account).sweep(IERC20(address(usdc))), 1_234_567_890);

        assertEq(usdc.balanceOf(owner), 1_234_567_890);
        assertEq(usdc.balanceOf(account), 0);
        assertEq(usdc.balanceOf(stranger), 0);
    }

    function testAnEmptyBalanceSweepsNothing() public {
        address account = factory.deploy(owner, 0);
        usdc.mint(owner, 5);

        vm.recordLogs();
        vm.prank(stranger);
        assertEq(SubAccount(account).sweep(IERC20(address(usdc))), 0);
        assertEq(vm.getRecordedLogs().length, 0);
        assertEq(usdc.balanceOf(owner), 5);
    }

    function testTokensPaidBeforeTheDeployAreSweptToTheOwner() public {
        // The vault pays the derived address before anything is deployed there.
        address predicted = factory.subAccountAddress(owner, 9);
        usdc.mint(predicted, 40e6);
        assertEq(predicted.code.length, 0);

        vm.prank(stranger);
        address account = factory.deploy(owner, 9);
        assertEq(account, predicted);
        vm.prank(stranger);
        assertEq(SubAccount(account).sweep(IERC20(address(usdc))), 40e6);
        assertEq(usdc.balanceOf(owner), 40e6);
        assertEq(usdc.balanceOf(account), 0);
    }

    function testACloneTakesNoEther() public {
        address account = factory.deploy(owner, 0);
        vm.deal(address(this), 2 ether);

        (bool plain,) = account.call{value: 1 ether}("");
        assertFalse(plain);
        (bool unknown,) = account.call{value: 1 ether}(hex"deadbeef");
        assertFalse(unknown);
        (bool withSweep,) = account.call{value: 1 ether}(abi.encodeCall(SubAccount.sweep, (IERC20(address(usdc)))));
        assertFalse(withSweep);
        assertEq(account.balance, 0);
    }

    function testTheImplementationIsTheConstructorsDeployment() public {
        address implementation = _implementation();
        assertEq(implementation, vm.computeCreateAddress(address(factory), 1));
        assertEq(implementation.code, address(new SubAccount()).code);
    }

    function testTheCloneInitCodeHashIsOpenZeppelinsMinimalClone() public view {
        bytes32 initCodeHash = keccak256(_cloneInitCode(_implementation()));
        assertEq(factory.cloneInitCodeHash(), initCodeHash);
        bytes32 salt = _salt(owner, 7);
        assertEq(
            Clones.predictDeterministicAddress(_implementation(), salt, address(factory)),
            _create2(address(factory), salt, initCodeHash)
        );
        assertEq(
            vm.computeCreate2Address(salt, initCodeHash, address(factory)),
            _create2(address(factory), salt, initCodeHash)
        );
    }

    function testRuntimeCodeDoesNotDependOnTheAddress() public {
        SubAccountFactory other = new SubAccountFactory();
        assertTrue(address(other) != address(factory));
        assertTrue(other.implementation() != factory.implementation());
        assertEq(keccak256(address(other).code), keccak256(address(factory).code));
        assertEq(keccak256(other.implementation().code), keccak256(factory.implementation().code));
    }

    function testFuzzSubAccountAddressIsTheEngineDerivation(address owner_, uint256 index) public {
        vm.assume(owner_ != address(0));
        bytes32 initCodeHash = factory.cloneInitCodeHash();
        address expected = _create2(address(factory), _salt(owner_, index), initCodeHash);
        assertEq(factory.subAccountAddress(owner_, index), expected);
        assertEq(factory.deploy(owner_, index), expected);
        assertEq(SubAccount(expected).owner(), owner_);
    }

    function testFuzzSweepPaysOnlyTheOwner(address owner_, address caller, uint256 amount) public {
        vm.assume(owner_ != address(0));
        address account = factory.deploy(owner_, 0);
        vm.assume(owner_ != account && caller != account);
        amount = bound(amount, 1, type(uint256).max);
        usdc.mint(account, amount);
        uint256 callerBefore = usdc.balanceOf(caller);

        vm.prank(caller);
        assertEq(SubAccount(account).sweep(IERC20(address(usdc))), amount);

        assertEq(usdc.balanceOf(owner_), amount);
        assertEq(usdc.balanceOf(account), 0);
        if (caller != owner_) assertEq(usdc.balanceOf(caller), callerBefore);
    }

    function testFuzzDistinctOwnersAndIndexesGetDistinctAddresses(address a, uint256 i, address b, uint256 j)
        public
        view
    {
        vm.assume(a != b || i != j);
        assertTrue(factory.subAccountAddress(a, i) != factory.subAccountAddress(b, j));
    }

    function _implementation() private view returns (address) {
        return factory.implementation();
    }
}
