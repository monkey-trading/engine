// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";

import {Challenger, IPoseidon2} from "../../src/sp1/Challenger.sol";
import {JaggedEval} from "../../src/sp1/JaggedEval.sol";
import {KoalaBear} from "../../src/sp1/KoalaBear.sol";
import {ICompressConstraints} from "../../src/sp1/ICompressConstraints.sol";
import {Multilinear} from "../../src/sp1/Multilinear.sol";
import {CompressAir} from "../../src/sp1/generated/CompressAir.sol";
import {CompressConstraints0, CompressConstraints1} from "../../src/sp1/generated/CompressConstraints.sol";

/// @notice Holds the verifier's primitives to SP1 6.10's own Rust code: every vector in
///         `fixtures/sp1/vectors.json` was computed by SP1's crates (`contracts/sp1-vectors`, `vectors.rs`).
contract Sp1PrimitivesTest is Test {
    using KoalaBear for uint256;
    using Challenger for Challenger.State;

    string internal json;
    IPoseidon2 internal hasher;

    function setUp() public {
        json = vm.readFile("test/fixtures/sp1/vectors.json");
        hasher = IPoseidon2(deployCode("Poseidon2KoalaBear.sol:Poseidon2KoalaBear"));
    }

    function _uints(string memory key) internal view returns (uint256[] memory) {
        return vm.parseJsonUintArray(json, key);
    }

    function _key(string memory a, uint256 i, string memory b) internal pure returns (string memory) {
        return string.concat(a, "[", vm.toString(i), "]", b);
    }

    function test_baseFieldMatchesSp1() public view {
        uint256[] memory a = _uints(".base.a");
        uint256[] memory b = _uints(".base.b");
        uint256[] memory add = _uints(".base.add");
        uint256[] memory sub = _uints(".base.sub");
        uint256[] memory mul = _uints(".base.mul");
        uint256[] memory inv = _uints(".base.inv");
        for (uint256 i = 0; i < a.length; ++i) {
            assertEq(KoalaBear.add(a[i], b[i]), add[i], "add");
            assertEq(KoalaBear.sub(a[i], b[i]), sub[i], "sub");
            assertEq(KoalaBear.mul(a[i], b[i]), mul[i], "mul");
            if (b[i] != 0) assertEq(KoalaBear.inv(b[i]), inv[i], "inv");
        }
    }

    function test_extensionFieldMatchesSp1() public view {
        uint256[] memory a = _uints(".ext.a");
        uint256[] memory b = _uints(".ext.b");
        uint256[] memory base = _uints(".ext.base");
        uint256[] memory add = _uints(".ext.add");
        uint256[] memory sub = _uints(".ext.sub");
        uint256[] memory mul = _uints(".ext.mul");
        uint256[] memory mulBase = _uints(".ext.mulBase");
        uint256[] memory inv = _uints(".ext.inv");
        for (uint256 i = 0; i < a.length; ++i) {
            assertEq(a[i].eAdd(b[i]), add[i], "add");
            assertEq(a[i].eSub(b[i]), sub[i], "sub");
            assertEq(a[i].eMul(b[i]), mul[i], "mul");
            assertEq(a[i].eMulBase(base[i]), mulBase[i], "mulBase");
            assertEq(b[i].eInv(), inv[i], "inv");
        }
    }

    function test_twoAdicGeneratorsMatchSp1() public view {
        uint256[] memory generators = _uints(".twoAdicGenerators");
        for (uint256 bits = 0; bits < generators.length; ++bits) {
            assertEq(KoalaBear.twoAdicGenerator(bits), generators[bits], "generator");
        }
    }

    function test_permutationMatchesSp1() public view {
        for (uint256 i = 0; i < 16; ++i) {
            uint256[] memory input = _uints(_key(".permute.inputs", i, ""));
            uint256[] memory output = _uints(_key(".permute.outputs", i, ""));
            uint256[16] memory state;
            for (uint256 j = 0; j < 16; ++j) {
                state[j] = input[j];
            }
            uint256[16] memory got = hasher.permute(state);
            for (uint256 j = 0; j < 16; ++j) {
                assertEq(got[j], output[j], "permutation");
            }
        }
    }

    function test_spongeAndCompressionMatchSp1() public view {
        uint256[] memory digests = _uints(".hash.digests");
        for (uint256 i = 0; i < digests.length; ++i) {
            assertEq(hasher.hash(_uints(_key(".hash.messages", i, ""))), digests[i], "sponge");
        }
        uint256[] memory left = _uints(".compress.left");
        uint256[] memory right = _uints(".compress.right");
        uint256[] memory out = _uints(".compress.out");
        for (uint256 i = 0; i < left.length; ++i) {
            assertEq(hasher.compress(left[i], right[i]), out[i], "compress");
        }
    }

    function test_challengerMatchesSp1() public view {
        uint256[] memory ops = _uints(".challenger.ops");
        uint256[] memory args = _uints(".challenger.args");
        uint256[] memory outs = _uints(".challenger.outs");
        Challenger.State memory c = Challenger.fresh(hasher);
        for (uint256 i = 0; i < ops.length; ++i) {
            uint256 op = ops[i];
            if (op == 0) {
                c.observe(args[i]);
            } else if (op == 1) {
                assertEq(c.sample(), outs[i], "sample");
            } else if (op == 2) {
                assertEq(c.sampleExt(), outs[i], "sampleExt");
            } else if (op == 3) {
                assertEq(c.sampleBits(args[i]), outs[i], "sampleBits");
            } else if (op == 4) {
                c.observeDigest(args[i]);
            } else {
                assertEq(c.checkWitness(args[i] & 0xff, args[i] >> 8) ? 1 : 0, outs[i], "checkWitness");
            }
            // A pack and an unpack keep the challenger as it is, as a run's state carries it.
            c = Challenger.unpack(c.pack(), c.hasher);
        }
    }

    function test_lagrangeAndGeqMatchSp1() public view {
        uint256[] memory eq = _uints(".lagrange.eq");
        uint256[] memory geq = _uints(".lagrange.geq");
        for (uint256 i = 0; i < eq.length; ++i) {
            uint256[] memory x = _uints(_key(".lagrange.x", i, ""));
            uint256[] memory y = _uints(_key(".lagrange.y", i, ""));
            uint256[] memory t = _uints(_key(".lagrange.thresholds", i, ""));
            assertEq(Multilinear.fullLagrangeEval(x, y), eq[i], "eq");
            assertEq(Multilinear.fullGeq(t, y), geq[i], "geq");
            // The base-point form agrees with the extension form on bits.
            assertEq(Multilinear.fullLagrangeEvalBase(t, y), Multilinear.fullLagrangeEval(t, y), "eq of bits");
        }
    }

    function test_multilinearEvaluationMatchesSp1() public view {
        uint256[] memory evals = _uints(".mle.evals");
        for (uint256 i = 0; i < evals.length; ++i) {
            uint256[] memory z = _uints(_key(".mle.points", i, ""));
            uint256[] memory values = _uints(_key(".mle.values", i, ""));
            uint256[] memory partial_ = _uints(_key(".mle.partial", i, ""));
            uint256[] memory table = Multilinear.partialLagrange(z);
            for (uint256 j = 0; j < table.length; ++j) {
                assertEq(table[j], partial_[j], "partial lagrange");
            }
            assertEq(Multilinear.evaluate(values, z), evals[i], "evaluate");
        }
    }

    function test_branchingProgramMatchesSp1() public view {
        uint256[] memory results = _uints(".branching.results");
        for (uint256 i = 0; i < results.length; ++i) {
            assertEq(
                JaggedEval.branchingProgram(
                    _uints(_key(".branching.rows", i, "")),
                    _uints(_key(".branching.indices", i, "")),
                    _uints(_key(".branching.prefixes", i, "")),
                    _uints(_key(".branching.nexts", i, ""))
                ),
                results[i],
                "branching program"
            );
        }
    }

    /// @notice Each chip's constraints, as its generated program folds them, are what SP1's own folder gives, at a
    ///         random row and at the zero row.
    function test_constraintProgramsMatchSp1() public {
        ICompressConstraints[2] memory evaluators = [
            ICompressConstraints(address(new CompressConstraints0())),
            ICompressConstraints(address(new CompressConstraints1()))
        ];
        uint256[] memory pv = _uints(".constraints.publicValues");
        uint256[] memory alphas = _uints(".constraints.alphas");
        uint256[] memory folds = _uints(".constraints.folds");
        uint256[] memory padded = _uints(".constraints.padded");
        for (uint256 chip = 0; chip < alphas.length; ++chip) {
            uint256[] memory main = _uints(_key(".constraints.main", chip, ""));
            uint256[] memory preprocessed = _uints(_key(".constraints.preprocessed", chip, ""));
            ICompressConstraints e = evaluators[CompressAir.evaluator(chip)];
            assertEq(e.fold(chip, main, preprocessed, pv, alphas[chip]), folds[chip], "constraints at a row");
            assertEq(
                e.fold(chip, new uint256[](main.length), new uint256[](preprocessed.length), pv, alphas[chip]),
                padded[chip],
                "constraints at the zero row"
            );
        }
    }

    /// @notice The gas of one permutation, one compression and a walk up 21 levels, each a call to the hash contract.
    function test_hashGas() public {
        uint256[16] memory state;
        uint256 before = gasleft();
        hasher.permute(state);
        uint256 permute = before - gasleft();
        before = gasleft();
        hasher.compress(1, 2);
        uint256 compress = before - gasleft();
        uint256[] memory siblings = new uint256[](21);
        before = gasleft();
        hasher.walk(3, 5, siblings);
        uint256 walk = before - gasleft();
        vm.snapshotValue("Sp1StepVerifier", "hashPermuteCall", permute);
        vm.snapshotValue("Sp1StepVerifier", "hashCompressCall", compress);
        vm.snapshotValue("Sp1StepVerifier", "hashWalk21Levels", walk);
    }

    function testFuzz_extensionInverseIsInverse(uint256 seed) public pure {
        uint256 a = KoalaBear.ext(
            uint256(keccak256(abi.encode(seed, 0))) % KoalaBear.P,
            uint256(keccak256(abi.encode(seed, 1))) % KoalaBear.P,
            uint256(keccak256(abi.encode(seed, 2))) % KoalaBear.P,
            uint256(keccak256(abi.encode(seed, 3))) % KoalaBear.P
        );
        vm.assume(a != 0);
        assertEq(a.eMul(a.eInv()), KoalaBear.ONE);
    }

    /// forge-config: default.allow_internal_expect_revert = true
    function test_zeroHasNoInverse() public {
        vm.expectRevert(KoalaBear.ZeroInverse.selector);
        KoalaBear.eInv(0);
    }
}
