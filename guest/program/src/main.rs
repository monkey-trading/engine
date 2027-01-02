//! The replay dispute's step as an SP1 guest: reads a step's input, runs it (`engine_core::guest::run_owned`) and commits
//! the statement its proof makes public. An input the step refuses panics, so no proof of it exists.
#![no_main]
sp1_zkvm::entrypoint!(main);

/// Reads the input, runs the step and commits its statement's ABI encoding.
pub fn main() {
    let input = sp1_zkvm::io::read_vec();
    let statement =
        engine_core::guest::run_owned(input).unwrap_or_else(|refusal| panic!("the step is refused: {refusal}"));
    sp1_zkvm::io::commit_slice(&statement.encode());
}
