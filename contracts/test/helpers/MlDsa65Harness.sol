// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";

/// @notice The ML-DSA-65 verifier, as the harness calls it.
interface IZknoxMlDsa65 {
    function setKey(bytes calldata pubkey) external returns (bytes memory pk);
    function verify(bytes calldata pk, bytes calldata m, bytes calldata signature, bytes calldata ctx)
        external
        view
        returns (bool);
}

/// @notice The on-chain key expansion, as the harness calls it.
interface IMlDsa65KeyExpander {
    function deploy(bytes calldata pk) external returns (address half0, address half1);
    function expand(bytes calldata pk) external view returns (bytes memory half0, bytes memory half1);
}

/// @title MlDsa65Harness
/// @notice Deploys the Keccak-f[1600] helper, the pinned verifier and the key expansion, and reads the
///         vectors `cargo run -p engine-wire --example ml_dsa_65_vectors` writes.
abstract contract MlDsa65Harness is Test {
    struct Key {
        bytes pk;
        bool expandable;
        bytes32 codeHash0;
        bytes32 codeHash1;
    }

    struct Case {
        string name;
        uint256 key;
        bytes msg;
        bytes ctx;
        bytes sig;
        uint256 rustCrypto;
        uint256 awsLc;
        uint256 libcrux;
        bool agree;
        bool expected;
    }

    string internal constant KEY_TYPE = "Key(bytes pk,bool expandable,bytes32 codeHash0,bytes32 codeHash1)";
    string internal constant CASE_TYPE =
        "Case(string name,uint256 key,bytes msg,bytes ctx,bytes sig,uint256 rustCrypto,uint256 awsLc,uint256 libcrux,bool agree,bool expected)";
    /// @dev The size of one expanded key half, and where its fields sit: the layout is fixed.
    uint256 internal constant HALF_BYTES = 20160;
    /// @dev Byte offset in a half of A[row 0][column 0]'s first word, and of t1[0]'s.
    uint256 internal constant A00_WORD0 = 512;
    uint256 internal constant T1_0_WORD0 = 17024;
    /// @dev Byte offset in a half of tr's 64 bytes.
    uint256 internal constant TR_AT = 16736;

    address internal helper;
    IZknoxMlDsa65 internal verifier;
    IMlDsa65KeyExpander internal expander;
    Key[] internal keys;
    /// @dev Each expanded key's 40-byte handle (its two pointers), by key index.
    mapping(uint256 => bytes) internal handles;

    function setUp() public virtual {
        bytes memory runtime = vm.parseBytes(
            string.concat("0x", vm.readFile(string.concat(vm.projectRoot(), "/test/pq/f1600/f1600_170.hex")))
        );
        // PUSH2 len, DUP1, PUSH2 11, PUSH0, CODECOPY, PUSH0, RETURN: deploys the helper's runtime as it is.
        bytes memory init = abi.encodePacked(hex"61", uint16(runtime.length), hex"8061000b5f395ff3", runtime);
        address deployed;
        assembly {
            deployed := create(0, add(init, 32), mload(init))
        }
        require(deployed != address(0), "the helper deploys");
        helper = deployed;
        verifier = IZknoxMlDsa65(vm.deployCode("ZKNOX_dilithium65.sol:ZKNOX_dilithium65", abi.encode(helper)));
        expander = IMlDsa65KeyExpander(vm.deployCode("MlDsa65KeyExpander.sol:MlDsa65KeyExpander", abi.encode(helper)));
        Key[] memory read = abi.decode(vm.parseJsonTypeArray(fixture("keys.json"), ".keys", KEY_TYPE), (Key[]));
        for (uint256 i = 0; i < read.length; i++) {
            keys.push(read[i]);
        }
    }

    /// @notice The fixture `name`'s text.
    function fixture(string memory name) internal view returns (string memory) {
        return vm.readFile(string.concat(vm.projectRoot(), "/test/fixtures/ml-dsa-65/", name));
    }

    /// @notice The cases of the fixture `name`.
    function cases(string memory name) internal view returns (Case[] memory) {
        return abi.decode(vm.parseJsonTypeArray(fixture(name), ".cases", CASE_TYPE), (Case[]));
    }

    /// @notice Key `index`'s handle, expanding it on chain the first time and holding both halves' code
    ///         hashes to the Rust expansion's. Empty for a key the expansion refuses, which it must.
    function handle(uint256 index) internal returns (bytes memory) {
        if (handles[index].length != 0) return handles[index];
        Key memory key = keys[index];
        if (!key.expandable) {
            vm.expectRevert();
            expander.deploy(key.pk);
            return "";
        }
        (address half0, address half1) = expander.deploy(key.pk);
        assertEq(half0.codehash, key.codeHash0, "half 0 is the canonical expansion");
        assertEq(half1.codehash, key.codeHash1, "half 1 is the canonical expansion");
        handles[index] = abi.encodePacked(half0, half1);
        return handles[index];
    }

    /// @notice The verifier's verdict, a revert counting as a refusal.
    function verdict(bytes memory pk, bytes memory m, bytes memory sig, bytes memory ctx)
        internal
        view
        returns (bool valid, bool reverted)
    {
        if (pk.length == 0) return (false, false);
        try verifier.verify(pk, m, sig, ctx) returns (bool ok) {
            return (ok, false);
        } catch {
            return (false, true);
        }
    }

    /// @notice Deploys two halves through the verifier's own `setKey`, which checks only their length.
    function store(bytes memory half0, bytes memory half1) internal returns (bytes memory) {
        return verifier.setKey(bytes.concat(half0, half1));
    }

    /// @notice The 32-bit field `field` of the word at byte `offset` of `half`, set to `value`.
    function setField(bytes memory half, uint256 offset, uint256 field, uint256 value) internal pure {
        uint256 shift = 32 * field;
        assembly {
            let p := add(add(half, 32), offset)
            let w := mload(p)
            w := or(and(w, not(shl(shift, 0xffffffff))), shl(shift, value))
            mstore(p, w)
        }
    }

    /// @notice The 32-bit field `field` of the word at byte `offset` of `half`.
    function getField(bytes memory half, uint256 offset, uint256 field) internal pure returns (uint256 value) {
        assembly {
            value := and(shr(mul(32, field), mload(add(add(half, 32), offset))), 0xffffffff)
        }
    }
}
