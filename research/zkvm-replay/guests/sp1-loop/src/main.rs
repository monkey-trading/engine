//! Runs a xorshift loop for as many rounds as its input's first eight bytes say, and commits the
//! result, padded to 32 bytes as the hosts read an output's first word: RISC-V ALU and memory
//! instructions at a cycle count the input sets.
#![no_main]
sp1_zkvm::entrypoint!(main);

pub fn main() {
    let input = sp1_zkvm::io::read_vec();
    let rounds = u64::from_le_bytes(input[..8].try_into().expect("eight bytes"));
    let mut table = [0u64; 64];
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    for i in 0..rounds {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let slot = (x % 64) as usize;
        table[slot] = table[slot].wrapping_add(x ^ i);
    }
    let sum = table.iter().fold(0u64, |acc, v| acc.wrapping_add(*v));
    let mut output = [0u8; 32];
    output[..8].copy_from_slice(&sum.to_le_bytes());
    sp1_zkvm::io::commit_slice(&output);
}
