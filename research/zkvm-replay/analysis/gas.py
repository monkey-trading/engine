"""The gas a contract would spend verifying a zkVM's STARK directly, with no pairing wrapper, from the
proof's measured size and the measured gas of each operation the verifier repeats (`gas/`).

    python -I analysis/gas.py <zkvm: risc0|sp1> <seal bytes> <zero bytes>

A hash-based verifier hashes every byte of the proof it reads: each Merkle path digest is compressed with
the node beside it, one permutation a digest, and each opened value is absorbed into its leaf's sponge.
RISC Zero 3.1.0 hashes with Poseidon2 over BabyBear at width 24, absorbing 16 elements (64 bytes) a
permutation and compressing two 8-element digests in one; SP1 6.10.0 with Poseidon2 over KoalaBear at
width 16, absorbing 8 elements (32 bytes) and compressing two digests in one. So the permutations lie
between seal/64 and seal/32 bytes for RISC Zero, and are about seal/32 for SP1. The algebra (the
constraint check at the out-of-domain point, FRI or sumcheck folding) is counted as 2,000 to 10,000
multiplications in a degree-4 extension, the one estimated term. Calldata costs 16 gas a non-zero byte and
4 a zero byte (EIP-2028). The per-operation gas is `gas/test/Parts.t.sol`'s and `gas/test/Unrolled.t.sol`'s.
"""

import math
import sys

# Measured, unrolled (`forge test -vv` in gas/): BabyBear at width 24 and KoalaBear at width 16.
PERMUTATION_GAS = {"risc0": 76_606, "sp1": 45_665}
EXT_MUL_GAS = 1_120
ARBITRUM_TX_GAS = 32_000_000


def main():
    zkvm, seal, zero = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
    calldata = 4 * zero + 16 * (seal - zero)
    low_perms = seal // 64 if zkvm == "risc0" else seal // 32
    high_perms = seal // 32
    algebra = (2_000 * EXT_MUL_GAS, 10_000 * EXT_MUL_GAS)
    unrolled = PERMUTATION_GAS[zkvm]
    low = calldata + low_perms * unrolled + algebra[0]
    high = calldata + high_perms * unrolled + algebra[1]
    print(f"{zkvm}: seal_bytes={seal} calldata_gas={calldata} permutations={low_perms}..{high_perms}")
    print(f"  unrolled Poseidon2 at {unrolled} gas: total_gas={low}..{high}")
    print(f"  transactions at {ARBITRUM_TX_GAS} gas: {math.ceil(low / ARBITRUM_TX_GAS)}..{math.ceil(high / ARBITRUM_TX_GAS)}")


if __name__ == "__main__":
    main()
