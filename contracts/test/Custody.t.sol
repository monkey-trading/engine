// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {LogHeads, hybridHeadDigest} from "../src/LogHeads.sol";
import {OperatorRegistry} from "../src/OperatorRegistry.sol";
import {OperatorSchedule} from "../src/OperatorSchedule.sol";
import {Vault} from "../src/Vault.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {ScheduleTest} from "./helpers/ScheduleTest.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {checkpointTerms} from "./helpers/CheckpointSigning.sol";
import {Vaults} from "./helpers/Vaults.sol";

/// The registry's vault and schedule, named together by the timelock and moved to another pair only
/// while rotation is off and no drawn turn of either schedule runs; the pair it leaves cannot act on the
/// one it follows. The tests also check that the registry leaves a vault, or changes the schedule under the
/// vault it follows, only once that vault's signer is retired. Naming a first schedule for the vault the
/// registry already follows needs no retirement.
contract CustodyTest is ScheduleTest {
    uint256 private constant NEXT_KEY = 0xbeef;

    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");
    address internal carol = makeAddr("carol");

    function setUp() public {
        _deploySchedule();
    }

    function test_TheTimelockNamesTheVaultAndTheScheduleTogether() public {
        _deployRegistry();
        OperatorSchedule own = _newSchedule();
        vm.expectRevert(OperatorRegistry.UnauthorizedGovernance.selector);
        registry.setCustody(address(vault), own);
        vm.expectEmit(address(registry));
        emit OperatorRegistry.CustodySet(address(vault), address(own));
        vm.prank(address(governance));
        registry.setCustody(address(vault), own);
        assertEq(address(registry.vault()), address(vault));
        assertEq(address(registry.schedule()), address(own));
    }

    function test_TheScheduleMustBeThisRegistrysOverLogHeadsThatFollowTheVault() public {
        OperatorSchedule other = schedule;
        _deployRegistry();
        vm.expectRevert(OperatorRegistry.InvalidSchedule.selector);
        vm.prank(address(governance));
        registry.setCustody(address(vault), other);

        // This registry's schedule, over log heads that follow another vault.
        Vault elsewhere = _newVault(NEXT_KEY);
        OperatorSchedule unpaired = _scheduleOver(new LogHeads(elsewhere));
        vm.expectRevert(OperatorRegistry.InvalidSchedule.selector);
        vm.prank(address(governance));
        registry.setCustody(address(vault), unpaired);

        OperatorSchedule own = _newSchedule();
        vm.expectRevert(OperatorRegistry.ZeroAddress.selector);
        vm.prank(address(governance));
        registry.setCustody(makeAddr("no code"), own);
        assertEq(address(registry.schedule()), address(0));

        vm.prank(address(governance));
        registry.setCustody(address(elsewhere), unpaired);
        assertEq(address(registry.vault()), address(elsewhere));
    }

    function test_ARegistryFollowsAVaultAloneUntilItNamesASchedule() public {
        _deployRegistry();
        OperatorSchedule none = OperatorSchedule(address(0));
        vm.prank(address(governance));
        registry.setCustody(address(vault), none);
        assertEq(address(registry.vault()), address(vault));
        assertEq(address(registry.schedule()), address(0));

        OperatorSchedule own = _newSchedule();
        vm.prank(address(governance));
        registry.setCustody(address(vault), own);
        vm.expectRevert(OperatorRegistry.InvalidSchedule.selector);
        vm.prank(address(governance));
        registry.setCustody(address(vault), none);
        assertEq(address(registry.schedule()), address(own), "once named, a schedule stays named");
    }

    function test_TheCustodyMovesOnlyWhileRotationIsOff() public {
        (Vault next, OperatorSchedule nextSchedule) = _nextPair();
        _retire(vault);
        _setRotation(true);
        vm.expectRevert(OperatorRegistry.RotationActive.selector);
        vm.prank(address(governance));
        registry.setCustody(address(next), nextSchedule);
        _setRotation(false);
        vm.prank(address(governance));
        registry.setCustody(address(next), nextSchedule);
        assertEq(address(registry.schedule()), address(nextSchedule));
    }

    function test_TheCustodyMovesOnlyOnceTheDrawnTurnsHaveRun() public {
        _rotateOne(alice);
        uint64 turn = _nextTurn() + 1;
        _relay(turn, keccak256("seed"));
        _draw(turn);
        vm.prank(address(governance));
        registry.setRotation(false);
        (Vault next, OperatorSchedule nextSchedule) = _nextPair();
        _retire(vault);
        uint64 until = schedule.turnsRunUntil();
        assertGt(until, block.timestamp);
        vm.expectRevert(abi.encodeWithSelector(OperatorRegistry.TurnsPending.selector, until));
        vm.prank(address(governance));
        registry.setCustody(address(next), nextSchedule);

        vm.warp(until);
        vm.prank(address(governance));
        registry.setCustody(address(next), nextSchedule);
        assertEq(address(registry.vault()), address(next));
        assertEq(registry.operatorGeneration(), 0, "the new schedule names no turn");
    }

    /// The move as the launch runbook batches it: the old pair stays on chain, and neither its schedule
    /// nor its log heads can act on the vault the registry now follows.
    function test_TheOldScheduleAndLogHeadsCannotActOnTheNewVault() public {
        Vault old = vault;
        OperatorSchedule oldSchedule = schedule;
        LogHeads oldHeads = logHeads;
        _runOneTurnAndStop(alice, bob);
        _retire(old);

        (Vault next, OperatorSchedule nextSchedule) = _nextPair();
        _govern(address(registry), abi.encodeCall(OperatorRegistry.setCustody, (address(next), nextSchedule)));
        _govern(address(next), abi.encodeCall(Vault.setRegistry, (address(registry))));
        _govern(
            address(registry),
            abi.encodeCall(
                OperatorRegistry.installOperator, (carol, _key(carol), _pqKeyId(_key(carol)), _digest(9), CONFIG)
            )
        );
        assertEq(address(nextSchedule.logHeads().vault()), address(next));
        assertEq(address(oldHeads.vault()), address(old));

        // The new vault takes a promotion and a generation only from the registry's schedule.
        address standby = _freshStandbyKey();
        vm.startPrank(address(oldSchedule));
        vm.expectRevert(Vault.UnauthorizedSchedule.selector);
        next.promoteSigner(standby, keccak256(_standbyPq(standby)));
        vm.expectRevert(Vault.UnauthorizedSchedule.selector);
        next.reserveGeneration();
        vm.stopPrank();
        vm.expectRevert(OperatorSchedule.NoTurn.selector);
        oldSchedule.promote();

        // With rotation back on, the old set cannot draw in the old schedule: the registry no longer names it.
        _setRotation(true);
        uint64 later = _nextTurn() + 1;
        _relay(later, keccak256("later seed"));
        vm.warp(oldSchedule.drawDeadline(later));
        vm.expectRevert(OperatorSchedule.RotationOff.selector);
        oldSchedule.draw(later);
        assertEq(next.signerEpoch(), 1);
        assertEq(next.checkpointSigner(), vm.addr(NEXT_KEY));
        assertEq(next.generationCounter(), 0, "nothing reserved a generation on the new vault");

        // The old log heads follow the old vault, whose signer is retired: no key posts there, the new
        // vault's included.
        _expectHeadRefused(oldHeads, privateKeyOf[makeAddr("enclave")]);
        _expectHeadRefused(oldHeads, NEXT_KEY);
    }

    /// While the vault it leaves still has a signer, the registry stays: that vault would read the new
    /// schedule's turns from then on, and name the release it folded before its own turns again.
    function test_TheCustodyLeavesAVaultOnlyOnceItsSignerIsRetired() public {
        (Vault next, OperatorSchedule nextSchedule) = _nextPair();
        address signer = vault.checkpointSigner();
        vm.expectRevert(abi.encodeWithSelector(OperatorRegistry.VaultSignerLive.selector, signer));
        vm.prank(address(governance));
        registry.setCustody(address(next), nextSchedule);
        // A new signer is live too.
        _govern(address(vault), abi.encodeCall(Vault.setSigner, (vm.addr(NEXT_KEY + 1), TEST_PQ_KEY)));
        vm.expectRevert(abi.encodeWithSelector(OperatorRegistry.VaultSignerLive.selector, vm.addr(NEXT_KEY + 1)));
        vm.prank(address(governance));
        registry.setCustody(address(next), nextSchedule);
        // Naming a schedule for the vault it already follows leaves no vault.
        _deployRegistry();
        vm.prank(address(governance));
        registry.setCustody(address(vault), OperatorSchedule(address(0)));
        OperatorSchedule own = _newSchedule();
        vm.prank(address(governance));
        registry.setCustody(address(vault), own);
        assertEq(address(registry.schedule()), address(own));
        assertEq(vault.checkpointSigner(), makeAddr("enclave"), "the vault it follows keeps its signer");
    }

    /// A registry that follows a vault alone, and elects, leaves it only once its signer is retired too:
    /// the liveness clock would read the next vault's checkpoints from then on.
    function test_AnElectingRegistryLeavesAVaultOnlyOnceItsSignerIsRetired() public {
        _deployRegistry();
        OperatorSchedule none = OperatorSchedule(address(0));
        vm.prank(address(governance));
        registry.setCustody(address(vault), none);
        Vault next = _newVault(NEXT_KEY);
        address signer = vault.checkpointSigner();
        vm.expectRevert(abi.encodeWithSelector(OperatorRegistry.VaultSignerLive.selector, signer));
        vm.prank(address(governance));
        registry.setCustody(address(next), none);

        _retire(vault);
        vm.prank(address(governance));
        registry.setCustody(address(next), none);
        assertEq(address(registry.vault()), address(next));
        assertEq(address(registry.schedule()), address(0));
    }

    /// A schedule that drew none of the vault's turns has it name the release it held before them again,
    /// so the schedule changes under the vault it follows only once that vault's signer is retired too.
    function test_TheScheduleChangesUnderAVaultOnlyOnceItsSignerIsRetired() public {
        _runOneTurnAndStop(alice, bob);
        bytes32 named = vault.currentRelease();
        OperatorSchedule fresh = _newSchedule();
        address signer = vault.checkpointSigner();
        vm.expectRevert(abi.encodeWithSelector(OperatorRegistry.VaultSignerLive.selector, signer));
        vm.prank(address(governance));
        registry.setCustody(address(vault), fresh);
        // Naming the same pair again changes nothing, and is held to the same rule.
        vm.expectRevert(abi.encodeWithSelector(OperatorRegistry.VaultSignerLive.selector, signer));
        vm.prank(address(governance));
        registry.setCustody(address(vault), schedule);
        assertEq(vault.currentRelease(), named, "the vault still names its last turn's release");

        _retire(vault);
        vm.prank(address(governance));
        registry.setCustody(address(vault), fresh);
        assertEq(address(registry.schedule()), address(fresh));
    }

    function test_TheVaultMustAnswerItsSigner() public {
        _deployRegistry();
        // MONKEY has code but no `checkpointSigner()`, so no later change could leave it.
        vm.expectRevert();
        vm.prank(address(governance));
        registry.setCustody(address(monkey), OperatorSchedule(address(0)));
        assertEq(address(registry.vault()), address(0));
    }

    function test_TheTimelockMovesTheRegistryBackOnceIdle() public {
        Vault old = vault;
        OperatorSchedule oldSchedule = schedule;
        (Vault next, OperatorSchedule nextSchedule) = _nextPair();
        _retire(old);
        _govern(address(registry), abi.encodeCall(OperatorRegistry.setCustody, (address(next), nextSchedule)));
        _retire(next);
        _govern(address(registry), abi.encodeCall(OperatorRegistry.setCustody, (address(old), oldSchedule)));
        assertEq(address(registry.vault()), address(old));
        assertEq(address(registry.schedule()), address(oldSchedule));
    }

    /// A schedule the registry has left draws no turn and witnesses no slot while rotation is on, even for
    /// a member the registry already names, so it holds no turn that would keep the registry from moving back.
    function test_AScheduleTheRegistryHasLeftDrawsAndWitnessesNothing() public {
        Vault old = vault;
        OperatorSchedule oldSchedule = schedule;
        _rotateOne(alice);
        _setRotation(false);
        _retire(old);
        (Vault next, OperatorSchedule nextSchedule) = _nextPair();
        _govern(address(registry), abi.encodeCall(OperatorRegistry.setCustody, (address(next), nextSchedule)));
        _govern(address(next), abi.encodeCall(Vault.setRegistry, (address(registry))));
        _govern(
            address(registry),
            abi.encodeCall(
                OperatorRegistry.installOperator, (alice, _key(alice), _pqKeyId(_key(alice)), _digest(1), CONFIG)
            )
        );
        _setRotation(true);
        next.syncRelease();
        uint64 turn = _nextTurn() + 1;
        _relay(turn, keccak256("seed"));
        vm.warp(oldSchedule.drawDeadline(turn));
        // The drawn member is the operator the registry names, on the release the new vault synced.
        vm.expectRevert(OperatorSchedule.RotationOff.selector);
        oldSchedule.draw(turn);
        assertEq(oldSchedule.turnsRunUntil(), 0, "the old schedule drew no turn");
        vm.expectRevert(OperatorSchedule.NoTurn.selector);
        oldSchedule.witness();

        _setRotation(false);
        _retire(next);
        vm.prank(address(governance));
        registry.setCustody(address(old), oldSchedule);
        assertEq(address(registry.schedule()), address(oldSchedule));
    }

    /// While a turn of the schedule the registry names now names the operator, the schedule it left
    /// witnesses no slot and the one it names does.
    function test_AScheduleTheRegistryHasLeftWitnessesNoSlotWhileTheNewOneHasATurn() public {
        Vault old = vault;
        OperatorSchedule oldSchedule = schedule;
        _retire(old);
        (Vault next, OperatorSchedule nextSchedule) = _nextPair();
        _govern(address(registry), abi.encodeCall(OperatorRegistry.setCustody, (address(next), nextSchedule)));
        _govern(address(next), abi.encodeCall(Vault.setRegistry, (address(registry))));
        _govern(
            address(registry),
            abi.encodeCall(
                OperatorRegistry.installOperator, (deployerKey, deployerKey, _pqKeyId(deployerKey), _digest(0), CONFIG)
            )
        );
        (vault, schedule, logHeads) = (next, nextSchedule, nextSchedule.logHeads());
        privateKeyOf[next.checkpointSigner()] = NEXT_KEY;
        _rotateOne(alice);
        next.syncRelease();
        uint64 turn = _nextTurn() + 1;
        _relay(turn, keccak256("seed"));
        assertEq(_draw(turn), alice);
        vm.warp(schedule.boundary(turn));
        assertGt(registry.operatorGeneration(), 0, "a turn of the new schedule names the operator");

        vm.expectRevert(OperatorSchedule.NoTurn.selector);
        oldSchedule.witness();
        assertTrue(nextSchedule.witness());
    }

    /// @dev Registers and rotates `a` and `b`, draws the next turn, turns rotation off and waits out the
    /// turns.
    function _runOneTurnAndStop(address a, address b) private {
        _rotateTwo(a, b);
        uint64 turn = _nextTurn() + 1;
        _relay(turn, keccak256("seed"));
        _draw(turn);
        _setRotation(false);
        vm.warp(schedule.turnsRunUntil());
    }

    /// @dev The guardian retires `target`'s signer.
    function _retire(Vault target) private {
        vm.prank(multisig);
        target.retireSigner();
    }

    /// @dev A launch vault on another token with `key` as its signer, and a schedule for this registry
    /// over log heads that follow it.
    function _nextPair() private returns (Vault next, OperatorSchedule nextSchedule) {
        next = _newVault(NEXT_KEY);
        nextSchedule = _scheduleOver(new LogHeads(next));
    }

    function _newVault(uint256 key) private returns (Vault) {
        return Vaults.deploy(
            new MockUSDC(),
            vm.addr(key),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            7 days,
            3 days,
            1 days,
            checkpointTerms(),
            new address[](0)
        );
    }

    /// @dev A schedule for this registry and the receiver, over `heads`, with the test heartbeat rule.
    function _scheduleOver(LogHeads heads) private returns (OperatorSchedule) {
        return new OperatorSchedule(
            registry,
            receiver,
            heads,
            _liveness(),
            _livenessMinimums(),
            _livenessMaximums(),
            _fitting(_livenessMinimums(), _livenessMaximums(), SWITCH_BUDGET),
            SWITCH_BUDGET,
            BLOCK_MILLIS
        );
    }

    /// @dev A first head for the current signer epoch of `heads`' vault, signed by `key`, is refused.
    function _expectHeadRefused(LogHeads heads, uint256 key) private {
        uint64 epoch = heads.vault().signerEpoch();
        bytes32 link = keccak256("link");
        bytes32 digest = keccak256(
            abi.encodePacked(
                "engine.log-head.v1",
                uint64(block.chainid),
                address(heads.vault()),
                epoch,
                uint64(1),
                link,
                uint64(0),
                bytes32(0)
            )
        );
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(key, hybridHeadDigest(digest, keccak256("unchecked ML-DSA-65 half")));
        vm.expectRevert(LogHeads.InvalidSigner.selector);
        heads.post(1, link, 0, bytes32(0), abi.encodePacked(r, s, v), "unchecked ML-DSA-65 half");
    }
}
