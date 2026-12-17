"""Writes `test/Unrolled.t.sol`: the operations of a Poseidon2 permutation fully unrolled in
assembly, the state at fixed memory slots, as a verifier tuned for gas would run it. Like `Parts.t.sol`'s
stand-ins it measures gas, with arbitrary constants and a simplified linear layer of the same operation
count per element, and is not a hash.

    python -I gas/unrolled.py > gas/test/Unrolled.t.sol
"""

FULL = 8
# (name, prime, S-box degree, width, partial rounds): BabyBear at width 16 and at width 24, RISC Zero's,
# and KoalaBear at width 16, SP1's.
FIELDS = [
    ("babybear_width16", 2013265921, 7, 16, 13),
    ("babybear_width24", 2013265921, 7, 24, 21),
    ("koalabear_width16", 2130706433, 3, 16, 20),
]


def slot(i):
    return hex(0x80 + 32 * i)


def permutation(p, degree, width, partial):
    lines = []
    for i in range(width):
        lines.append(f"mstore({slot(i)}, {i + 1})")
    for round_ in range(FULL):
        lines.append("{ let sum := 0")
        for i in range(width):
            lines.append(f"{{ let x := addmod(mload({slot(i)}), {round_ * width + i + 1}, {p})")
            if degree == 3:
                lines.append(f"x := mulmod(mulmod(x, x, {p}), x, {p})")
            else:
                lines.append(f"let c := mulmod(mulmod(x, x, {p}), x, {p}) x := mulmod(mulmod(c, c, {p}), x, {p})")
            lines.append(f"mstore({slot(i)}, x) sum := addmod(sum, x, {p}) }}")
        for i in range(width):
            lines.append(f"{{ let x := mload({slot(i)}) mstore({slot(i)}, addmod(addmod(x, x, {p}), sum, {p})) }}")
        lines.append("}")
    for round_ in range(partial):
        lines.append(f"{{ let x := addmod(mload({slot(0)}), {round_ + 1}, {p})")
        if degree == 3:
            lines.append(f"x := mulmod(mulmod(x, x, {p}), x, {p})")
        else:
            lines.append(f"let c := mulmod(mulmod(x, x, {p}), x, {p}) x := mulmod(mulmod(c, c, {p}), x, {p})")
        lines.append(f"mstore({slot(0)}, x) }}")
        lines.append("{ let sum := 0")
        for i in range(width):
            lines.append(f"sum := addmod(sum, mload({slot(i)}), {p})")
        for i in range(width):
            lines.append(f"mstore({slot(i)}, addmod(mulmod(mload({slot(i)}), {i + 2}, {p}), sum, {p}))")
        lines.append("}")
    lines.append(f"out := mload({slot(0)})")
    return "\n                ".join(lines)


def main():
    print("// SPDX-License-Identifier: Apache-2.0")
    print("// Written by `gas/unrolled.py`; do not edit by hand.")
    print("pragma solidity 0.8.36;")
    print()
    print("/// A Poseidon2 permutation's operations, fully unrolled in assembly with the state at fixed")
    print("/// memory slots: the gas a verifier tuned for gas spends a permutation. One contract a permutation, so")
    print("/// `forge build --sizes` gives each one's bytecode; `forge test -vv` prints each one's gas as")
    print("/// `gas_per_poseidon2_<field>_<width>_unrolled`. Arbitrary constants: it measures gas, and is not a hash.")
    for name, p, degree, width, partial in FIELDS:
        contract = "Unrolled" + "".join(part.capitalize() for part in name.split("_"))
        print()
        print(f"contract {contract} {{")
        print("    event log_named_uint(string key, uint256 val);")
        print()
        print(f"    function permute() internal pure returns (uint256 out) {{")
        print("        assembly {")
        print("            // The state sits at 0x80, where a test function's free memory starts; nothing is allocated before it.")
        print("            {")
        print("                " + permutation(p, degree, width, partial))
        print("            }")
        print("        }")
        print("    }")
        print()
        print(f"    function test_poseidon2_{name}_unrolled() public {{")
        print("        uint256 reps = 50;")
        print("        uint256 out;")
        print("        uint256 start = gasleft();")
        print("        for (uint256 r = 0; r < reps; r++) {")
        print("            out ^= permute();")
        print("        }")
        print(f"        emit log_named_uint(\"gas_per_poseidon2_{name}_unrolled\", (start - gasleft()) / reps);")
        print(f"        require(out < {p}, \"kept\");")
        print("    }")
        print("}")


if __name__ == "__main__":
    main()
