//! The `sp1-verifier-vectors` command line: each command's arguments, passed to the library's command.

use std::path::Path;

use anyhow::{Result, bail};

/// Runs the command the arguments name.
/// Error cases:
/// - the arguments name no command
/// - the command fails
fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        #[cfg(feature = "prove")]
        ["prove", elf, statement, out] => {
            sp1_verifier_vectors::prove(Path::new(elf), Path::new(statement), Path::new(out))
        }
        ["parts", dir, contracts] => sp1_verifier_vectors::write_parts(Path::new(dir), Path::new(contracts)),
        ["inspect", dir] => {
            print!("{}", sp1_verifier_vectors::inspect(Path::new(dir))?);
            Ok(())
        }
        ["stats"] => {
            print!("{}", sp1_verifier_vectors::stats());
            Ok(())
        }
        ["generate", contracts] => sp1_verifier_vectors::write_generated(Path::new(contracts)),
        ["vectors", contracts] => sp1_verifier_vectors::write_vectors(Path::new(contracts)),
        ["check", contracts] => sp1_verifier_vectors::check(Path::new(contracts)),
        _ => bail!(
            "usage: sp1-verifier-vectors <generate|vectors|check> <contracts dir>, parts <fixture dir> <contracts dir>, inspect <fixture dir> or stats"
        ),
    }
}
