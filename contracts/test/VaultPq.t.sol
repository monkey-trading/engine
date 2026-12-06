// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {PqVerifier} from "../src/PqVerifier.sol";
import {Vault} from "../src/Vault.sol";
import {WithdrawalTest} from "./helpers/WithdrawalTest.sol";
import {MockPqVerifier, TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";

/// @notice A `PqVerifier` stand-in that replies with something other than one word: `mode` 0 reverts, 1 returns
///         no data, 2 returns the magic value alone (four bytes), 3 returns it followed by a second word, 4
///         returns it with a low bit set, and anything else burns its gas.
contract MalformedPqVerifier {
    uint256 internal immutable mode;

    constructor(uint256 mode_) {
        mode = mode_;
    }

    fallback() external {
        uint256 m = mode;
        bytes4 magic = PqVerifier.verify.selector;
        assembly {
            mstore(0, magic)
            switch m
            case 0 { revert(0, 32) }
            case 1 { return(0, 0) }
            case 2 { return(0, 4) }
            case 3 { return(0, 64) }
            case 4 {
                mstore(0, or(magic, 1))
                return(0, 32)
            }
            default {
                for {} 1 {} {}
            }
        }
    }
}

/// @notice Stands in for the operator registry, naming `schedule` as the one contract that may promote.
contract ScheduleOnlyRegistry {
    address public immutable schedule;

    constructor(address schedule_) {
        schedule = schedule_;
    }

    function rotationState() external pure returns (bool, bytes32, uint64, uint64) {
        return (false, 0, 0, 0);
    }
}

/// @notice The vault's hybrid signer: ECDSA first, then the ML-DSA half through `pqVerifier`, against each
///         signer epoch's pair; an epoch a promotion began checks ECDSA alone.
contract VaultPqTest is WithdrawalTest {
    bytes32 internal constant NEXT_PQ_KEY = keccak256("next enclave ML-DSA-65 key");

    /// @notice A verifier that accepts every ML-DSA signature still lets no checkpoint or withdrawal through
    ///         on another key's ECDSA signature, or on none.
    function test_anAcceptingVerifierLetsNoBadEcdsaSignatureThrough() public {
        assertEq(address(vault.pqVerifier()), address(acceptingPqVerifier()));
        bytes memory wrong = checkpointBy(1, KEY + 1);
        vm.expectRevert(Vault.InvalidCheckpointSigner.selector);
        vault.postCheckpoint(1, keccak256("root"), false, 0, 0, wrong, "accepted anyway");
        vm.expectRevert(abi.encodeWithSelector(ECDSA.ECDSAInvalidSignatureLength.selector, 0));
        vault.postCheckpoint(1, keccak256("root"), false, 0, 0, "", "accepted anyway");

        Vault.Withdrawal memory withdrawal = _approval(1, 10e6);
        _postApproval(withdrawal);
        vm.expectRevert(Vault.InvalidWithdrawalSigner.selector);
        vault.withdraw(withdrawal, 10, new bytes32[](0), _sign(vault, withdrawal, KEY + 1), "accepted anyway");
        assertFalse(vault.usedNonces(trader, 1));
        vault.withdraw(withdrawal, 10, new bytes32[](0), _sign(vault, withdrawal, KEY), "accepted anyway");
        assertEq(usdc.balanceOf(trader), 10e6);
    }

    /// @notice A verifier that refuses every ML-DSA signature stops checkpoints and withdrawals signed by the
    ///         right ECDSA key, until the timelock points the vault at another.
    function test_aRefusingVerifierStopsCheckpointsUntilTheTimelockRepoints() public {
        Vault.Withdrawal memory withdrawal = _approval(1, 10e6);
        _postApproval(withdrawal);
        _govern(address(vault), abi.encodeCall(Vault.setPqVerifier, (refusing())));
        bytes memory signature = checkpointBy(11, KEY);
        bytes32 parent = vault.latestRoot();
        vm.expectRevert(Vault.InvalidPqSignature.selector);
        vault.postCheckpoint(11, keccak256("root"), true, 10, parent, signature, "");
        withdrawal.issuedAt = uint64(block.timestamp);
        withdrawal.expiresAt = uint64(block.timestamp + 1 days);
        bytes memory paid = _sign(vault, withdrawal, KEY);
        vm.expectRevert(Vault.InvalidPqSignature.selector);
        vault.withdraw(withdrawal, 10, new bytes32[](0), paid, "");

        PqVerifier repaired = acceptingPqVerifier();
        _govern(address(vault), abi.encodeCall(Vault.setPqVerifier, (repaired)));
        assertEq(address(vault.pqVerifier()), address(repaired));
        signature = checkpointBy(11, KEY);
        vault.postCheckpoint(11, keccak256("root"), true, 10, parent, signature, "");
        assertEq(vault.latestSeq(), 11);
        withdrawal.issuedAt = uint64(block.timestamp);
        withdrawal.expiresAt = uint64(block.timestamp + 1 days);
        vault.withdraw(withdrawal, 10, new bytes32[](0), _sign(vault, withdrawal, KEY), "");
        assertEq(usdc.balanceOf(trader), 10e6);
    }

    /// @notice Only one word holding the magic value accepts: an address with no code, a revert, no data, the
    ///         magic value in four bytes, followed by more, or with other bits set, a call that runs out of gas,
    ///         and the refusal word each stop the checkpoint. `setPqVerifier` refuses an address with no code, so
    ///         that case is written to the vault's storage directly.
    function test_anythingButTheMagicWordAtTheVerifiersSlotIsARefusal() public {
        address[8] memory slots = [
            makeAddr("an externally owned account"),
            address(new MalformedPqVerifier(0)),
            address(new MalformedPqVerifier(1)),
            address(new MalformedPqVerifier(2)),
            address(new MalformedPqVerifier(3)),
            address(new MalformedPqVerifier(4)),
            address(new MalformedPqVerifier(5)),
            address(refusing())
        ];
        bytes memory signature = checkpointBy(1, KEY);
        for (uint256 i = 0; i < slots.length; i++) {
            storePqVerifier(slots[i]);
            assertEq(address(vault.pqVerifier()), slots[i]);
            vm.expectRevert(Vault.InvalidPqSignature.selector);
            // The vault forwards all its gas, so a verifier that burns it is given a bounded call.
            vault.postCheckpoint{gas: 5_000_000}(1, keccak256("root"), false, 0, 0, signature, "");
        }
        assertFalse(vault.hasCheckpoint());
    }

    /// @notice The vault checks ECDSA before it runs the ML-DSA check: under a verifier that refuses everything, a
    ///         checkpoint and a withdrawal signed by another key fail on their ECDSA half.
    function test_mlDsaNeverRunsBeforeEcdsa() public {
        Vault.Withdrawal memory withdrawal = _approval(1, 10e6);
        _postApproval(withdrawal);
        _govern(address(vault), abi.encodeCall(Vault.setPqVerifier, (refusing())));
        bytes memory wrong = checkpointBy(11, KEY + 1);
        bytes32 parent = vault.latestRoot();
        vm.expectRevert(Vault.InvalidCheckpointSigner.selector);
        vault.postCheckpoint(11, keccak256("root"), true, 10, parent, wrong, "");
        withdrawal.issuedAt = uint64(block.timestamp);
        withdrawal.expiresAt = uint64(block.timestamp + 1 days);
        bytes memory paid = _sign(vault, withdrawal, KEY + 1);
        vm.expectRevert(Vault.InvalidWithdrawalSigner.selector);
        vault.withdraw(withdrawal, 10, new bytes32[](0), paid, "");
    }

    /// @notice Neither the guardian, the timelock's proposer nor anyone else repoints the verifier; the
    ///         timelock does, to a contract with code, with an event naming both.
    function test_onlyTheTimelockRepointsTheVerifier() public {
        PqVerifier next = refusing();
        address[3] memory callers = [multisig, trader, vm.addr(KEY)];
        for (uint256 i = 0; i < callers.length; i++) {
            vm.prank(callers[i]);
            vm.expectRevert(Vault.UnauthorizedGovernance.selector);
            vault.setPqVerifier(next);
        }
        address[2] memory codeless = [address(0), makeAddr("no code")];
        for (uint256 i = 0; i < codeless.length; i++) {
            vm.prank(address(governance));
            vm.expectRevert(Vault.ZeroAddress.selector);
            vault.setPqVerifier(PqVerifier(codeless[i]));
        }
        vm.expectEmit(address(vault));
        emit Vault.PqVerifierChanged(address(vault.pqVerifier()), address(next));
        vm.prank(address(governance));
        vault.setPqVerifier(next);
        assertEq(address(vault.pqVerifier()), address(next));
    }

    function test_theConstructorTakesThePairAndAVerifierWithCode() public {
        PqVerifier accepting = acceptingPqVerifier();
        vm.expectRevert(Vault.NoPqKey.selector);
        new Vault(usdc, vm.addr(KEY), 0, accepting, governance, multisig, EXIT_PERIOD, CLAIM_WINDOW, STALE_AFTER);
        vm.expectRevert(Vault.ZeroAddress.selector);
        new Vault(
            usdc,
            vm.addr(KEY),
            TEST_PQ_KEY,
            PqVerifier(makeAddr("no code")),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER
        );
        assertEq(vault.signerPqAtEpoch(1), TEST_PQ_KEY);
        assertEq(vault.checkpointSignerPq(), TEST_PQ_KEY);
    }

    /// @notice `setSigner` installs a pair in a new epoch and refuses a zero PQ key id; each epoch keeps its own.
    function test_setSignerInstallsThePairAndRefusesAZeroPqKey() public {
        vm.prank(address(governance));
        vm.expectRevert(Vault.NoPqKey.selector);
        vault.setSigner(vm.addr(KEY + 1), 0);

        vm.expectEmit(address(vault));
        emit Vault.SignerChanged(vm.addr(KEY), vm.addr(KEY + 1), NEXT_PQ_KEY, 2);
        vm.prank(address(governance));
        vault.setSigner(vm.addr(KEY + 1), NEXT_PQ_KEY);
        assertEq(vault.signerPqAtEpoch(1), TEST_PQ_KEY);
        assertEq(vault.signerPqAtEpoch(2), NEXT_PQ_KEY);
        assertEq(vault.checkpointSignerPq(), NEXT_PQ_KEY);
        assertEq(vault.signerAtEpoch(2), vm.addr(KEY + 1));
    }

    /// @notice An epoch a promotion began holds no PQ key and posts and pays on ECDSA alone, even under a
    ///         verifier that refuses everything; the pair the timelock installs next never accepts ECDSA alone.
    function test_aPromotedEpochChecksEcdsaAloneUntilTheTimelockInstallsAPair() public {
        address schedule = makeAddr("schedule");
        _govern(address(vault), abi.encodeCall(Vault.setRegistry, (address(new ScheduleOnlyRegistry(schedule)))));
        _govern(address(vault), abi.encodeCall(Vault.setPqVerifier, (refusing())));

        bytes memory classical = checkpointBy(1, KEY);
        vm.expectRevert(Vault.InvalidPqSignature.selector);
        vault.postCheckpoint(1, keccak256("root"), false, 0, 0, classical, "");

        vm.expectEmit(address(vault));
        emit Vault.SignerChanged(vm.addr(KEY), vm.addr(KEY + 1), 0, 2);
        vm.prank(schedule);
        vault.promoteSigner(vm.addr(KEY + 1));
        assertEq(vault.signerPqAtEpoch(2), bytes32(0));
        assertEq(vault.checkpointSignerPq(), bytes32(0));
        Vault.Withdrawal memory withdrawal = _approval(1, 10e6);
        _post(vault, withdrawal.approvedSeq, _root(withdrawal, new bytes32[](0)), KEY + 1);
        assertEq(vault.latestSeq(), 10, "a checkpoint on ECDSA alone");
        vault.withdraw(withdrawal, 10, new bytes32[](0), _sign(vault, withdrawal, KEY + 1), "");
        assertEq(usdc.balanceOf(trader), 10e6, "a withdrawal on ECDSA alone");

        _govern(address(vault), abi.encodeCall(Vault.setSigner, (vm.addr(KEY + 2), NEXT_PQ_KEY)));
        assertEq(vault.checkpointSignerPq(), NEXT_PQ_KEY);
        bytes memory next = checkpointBy(11, KEY + 2);
        bytes32 parent = vault.latestRoot();
        vm.expectRevert(Vault.InvalidPqSignature.selector);
        vault.postCheckpoint(11, keccak256("root"), true, 10, parent, next, "");
        _govern(address(vault), abi.encodeCall(Vault.setPqVerifier, (acceptingPqVerifier())));
        next = checkpointBy(11, KEY + 2);
        vault.postCheckpoint(11, keccak256("root"), true, 10, parent, next, "");
        assertEq(vault.latestSeq(), 11);
    }

    // ── Helpers ──

    /// @notice Writes `verifier` into the low 160 bits of the vault's storage slot holding `pqVerifier`, which
    ///         it shares with `signerSince`.
    function storePqVerifier(address verifier) internal {
        uint256 held = uint160(address(vault.pqVerifier()));
        for (uint256 i = 0; i < 64; i++) {
            uint256 word = uint256(vm.load(address(vault), bytes32(i)));
            if (uint160(word) != held) continue;
            vm.store(address(vault), bytes32(i), bytes32((word >> 160 << 160) | uint160(verifier)));
            return;
        }
        revert("no slot holds the verifier");
    }

    function refusing() internal returns (PqVerifier) {
        return PqVerifier(address(new MockPqVerifier(0xffffffff)));
    }

    /// @notice `key`'s ECDSA signature over the checkpoint at `seq` with root "root", extending the vault's
    ///         latest.
    function checkpointBy(uint64 seq, uint256 key) internal view returns (bytes memory) {
        bytes32 digest = keccak256(
            abi.encodePacked(
                "engine.checkpoint.v2",
                uint64(block.chainid),
                address(vault),
                seq,
                keccak256("root"),
                vault.hasCheckpoint(),
                vault.latestSeq(),
                vault.latestRoot()
            )
        );
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(key, digest);
        return abi.encodePacked(r, s, v);
    }
}
