"""Prints a range for the gas that a contract would spend to verify a zkVM's STARK directly, with no pairing
wrapper.

    python -I analysis/gas.py <zkvm: risc0|sp1> <seal bytes> <zero bytes>

The script prints three lines. The first gives the calldata gas and the range of permutations. The second
gives the total gas range. The third gives the range of Arbitrum transactions that the total needs, at
32,000,000 gas a transaction.

The estimate uses the proof's measured size and the measured gas of the operations that the verifier repeats.
The gas of each operation comes from `gas/test/Parts.t.sol` and `gas/test/Unrolled.t.sol`.

A hash-based verifier hashes every byte of the proof that it reads. It compresses each Merkle path digest with
the node beside it, which takes one permutation for each digest. It also absorbs each opened value into the
sponge of its leaf.

- RISC Zero 3.1.0 hashes with Poseidon2 over BabyBear at width 24. One permutation absorbs 16 elements, which
  are 64 bytes, or compresses two 8-element digests.
- SP1 6.10.0 hashes with Poseidon2 over KoalaBear at width 16. One permutation absorbs 8 elements, which are
  32 bytes, or compresses two digests.

The number of permutations therefore lies between seal/64 and seal/32 for RISC Zero, and is about seal/32 for
SP1. The algebra is the constraint check at the out-of-domain point and the FRI or
sumcheck folding. It is estimated as 2,000 to 10,000 multiplications in a degree-4 extension, and it is the
only estimated term. Calldata costs 16 gas for each non-zero byte and 4 gas for each zero byte, as EIP-2028
sets.

The script does not verify a proof. It only does arithmetic on the sizes that it receives.
"""

import math
import sys

# The gas of one unrolled Poseidon2 permutation, as `forge test -vv` in `gas/` measures it. The RISC Zero value
# is for BabyBear at width 24. The SP1 value is for KoalaBear at width 16.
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
