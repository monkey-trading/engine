//! `engine-guest`: runs the replay dispute's SP1 guest (`guest/program`) on the CPU; its commands are in the library.

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use engine_core::eip712::B256;
use engine_guest_host::{execute, program_hash, prove, read_elf, verify, verifying_key};

#[derive(Parser)]
#[command(name = "engine-guest", about = "Runs the replay dispute's SP1 guest on the CPU")]
struct Cli {
    #[command(subcommand)]
    command: Run,
}

#[derive(Subcommand)]
enum Run {
    /// Prints the guest's program hash.
    Program { elf: PathBuf },
    /// Runs the guest on each input without proving.
    Execute {
        elf: PathBuf,
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
    },
    /// Proves a step, compressed, verifies the proof and saves it.
    Prove { elf: PathBuf, input: PathBuf, proof: PathBuf },
    /// Verifies a proof under the guest a release records.
    Verify {
        elf: PathBuf,
        proof: PathBuf,
        /// The program hash the release records.
        #[arg(long)]
        program: B256,
        /// The release the disputed checkpoint binds, which the statement must name.
        #[arg(long)]
        release: Option<B256>,
        /// A statement computed natively, which the proof's must be.
        #[arg(long)]
        statement: Option<PathBuf>,
    },
}

/// Runs the command the arguments name.
fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Run::Program { elf } => {
            let vk = verifying_key(&read_elf(&elf)?)?;
            println!("{}", program_hash(&vk));
        }
        Run::Execute { elf, inputs } => execute(&read_elf(&elf)?, &inputs)?,
        Run::Prove { elf, input, proof } => prove(read_elf(&elf)?, &input, &proof)?,
        Run::Verify { elf, proof, program, release, statement } => {
            verify(&read_elf(&elf)?, &proof, program, release, statement.as_deref())?
        }
    }
    Ok(())
}
