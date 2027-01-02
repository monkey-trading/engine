"""Writes the Solidity test `test/Unrolled.t.sol`, which measures the gas of a Poseidon2 permutation that is
fully unrolled in assembly.

    python -I gas/unrolled.py > gas/test/Unrolled.t.sol

The generated code stores the state at fixed memory slots, as a verifier tuned for gas would. It follows the
rounds and the linear layers of Poseidon2 as Plonky3 builds them.

- An external layer runs before the first round and after each full round. It multiplies each group of four
  elements by the 4x4 matrix, then adds to each element the sum of the elements at the same position in all
  the groups.
- An internal layer runs after each partial round. It multiplies the state by a diagonal and adds the
  state's sum.

The round constants and the diagonal are arbitrary. The generated code therefore measures gas and bytecode
size, and it is not a hash.

The script does not run the test. `forge test -vv` in `gas/` does.

`analysis/gas.py` hard-codes two of the measured figures. They are the RISC Zero permutation at width 24 and
the SP1 permutation at width 16.
"""

FULL = 8
# Each entry is (name, prime, S-box degree, width, partial rounds). The two BabyBear entries are RISC Zero's
# configurations, at width 16 and at width 24. The KoalaBear entry is SP1's, at width 16.
FIELDS = [
    ("babybear_width16", 2013265921, 7, 16, 13),
    ("babybear_width24", 2013265921, 7, 24, 21),
    ("koalabear_width16", 2130706433, 3, 16, 20),
]


def slot(i):
    return hex(0x80 + 32 * i)


def external_layer(p, width):
    """Returns the assembly lines of one external layer.

    The layer multiplies each group of four elements by the 4x4 matrix. It then adds to each element the sum
    of the elements at the same position in every group. All arithmetic is modulo `p`.
    """
    lines = []
    for chunk in range(width // 4):
        a = [slot(4 * chunk + k) for k in range(4)]
        lines.append(
            f"{{ let x0 := mload({a[0]}) let x1 := mload({a[1]}) let x2 := mload({a[2]}) let x3 := mload({a[3]})"
            f" let t01 := addmod(x0, x1, {p}) let t23 := addmod(x2, x3, {p}) let t0123 := addmod(t01, t23, {p})"
            f" let t01123 := addmod(t0123, x1, {p}) let t01233 := addmod(t0123, x3, {p})"
            f" mstore({a[3]}, addmod(t01233, addmod(x0, x0, {p}), {p}))"
            f" mstore({a[1]}, addmod(t01123, addmod(x2, x2, {p}), {p}))"
            f" mstore({a[0]}, addmod(t01123, t01, {p})) mstore({a[2]}, addmod(t01233, t23, {p})) }}"
        )
    for k in range(4):
        terms = [f"mload({slot(4 * chunk + k)})" for chunk in range(width // 4)]
        total = terms[0]
        for term in terms[1:]:
            total = f"addmod({total}, {term}, {p})"
        lines.append(f"{{ let s := {total}")
        for chunk in range(width // 4):
            at = slot(4 * chunk + k)
            lines.append(f"mstore({at}, addmod(mload({at}), s, {p}))")
        lines.append("}")
    return lines


def permutation(p, degree, width, partial):
    lines = []
    for i in range(width):
        lines.append(f"mstore({slot(i)}, {i + 1})")
    lines.extend(external_layer(p, width))
    for round_ in range(FULL):
        for i in range(width):
            lines.append(f"{{ let x := addmod(mload({slot(i)}), {round_ * width + i + 1}, {p})")
            if degree == 3:
                lines.append(f"x := mulmod(mulmod(x, x, {p}), x, {p})")
            else:
                lines.append(f"let c := mulmod(mulmod(x, x, {p}), x, {p}) x := mulmod(mulmod(c, c, {p}), x, {p})")
            lines.append(f"mstore({slot(i)}, x) }}")
        lines.extend(external_layer(p, width))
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
