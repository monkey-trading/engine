//! Commits the bytes it reads as its public values: the fixture proofs' statement, so a proof's committed digest is
//! the statement's SHA-256 as the replay dispute guest's is.
#![no_main]
sp1_zkvm::entrypoint!(main);

pub fn main() {
    let statement = sp1_zkvm::io::read_vec();
    sp1_zkvm::io::commit_slice(&statement);
}
