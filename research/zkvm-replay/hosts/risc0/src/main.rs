//! Executes or proves the step's RISC Zero guest on the CPU.
//!
//! - `zkreplay-host-risc0 execute <elf> <witness> ...`: one JSON line per witness, with the user
//!   cycles, the segments and each phase's cycles.
//! - `zkreplay-host-risc0 prove <elf> <witness> <composite|succinct> <poseidon2|sha-256> <po2> <receipt out>`:
//!   proves and verifies, and prints the proving time, the cycles proven and the receipt's size. Run
//!   it under `/usr/bin/time -l` for peak memory.

use std::time::Instant;

use risc0_zkvm::{ExecutorEnv, ProverOpts, VerifierContext, default_executor, default_prover};

fn env<'a>(witness: &'a [u8], stdout: &'a mut Vec<u8>, po2: u32) -> ExecutorEnv<'a> {
    ExecutorEnv::builder().write_slice(witness).stdout(stdout).segment_limit_po2(po2).build().expect("an environment")
}

fn phases(stdout: &[u8]) -> String {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("phase "))
        .map(|line| {
            let (name, cycles) = line.split_once(' ').expect("a phase and its cycles");
            format!("\"{name}\":{cycles}")
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // The guest's ELF joined to the kernel it runs under, as `risc0-build` joins them.
    let user_elf = std::fs::read(&args[2]).expect("an ELF");
    let elf = risc0_binfmt::ProgramBinary::new(&user_elf, risc0_zkos_v1compat::V1COMPAT_ELF).encode();
    match args[1].as_str() {
        "execute" => {
            for path in &args[3..] {
                let witness = std::fs::read(path).expect("a witness");
                let mut stdout = Vec::new();
                let began = Instant::now();
                let session = default_executor().execute(env(&witness, &mut stdout, 20), &elf).expect("the guest runs");
                let execute_s = began.elapsed().as_secs_f64();
                let padded: u64 = session.segments.iter().map(|s| 1u64 << s.po2).sum();
                println!(
                    "{{\"zkvm\":\"risc0\",\"witness\":\"{path}\",\"cycles\":{},\"segments\":{},\"padded_cycles\":{padded},\"execute_s\":{execute_s:.3},\"output\":\"{}\",\"phases\":{{{}}}}}",
                    session.cycles(),
                    session.segments.len(),
                    hex(&session.journal.bytes[..32]),
                    phases(&stdout),
                );
            }
        }
        "prove" => {
            let (path, kind, hashfn, po2, out) = (&args[3], args[4].as_str(), &args[5], &args[6], &args[7]);
            let po2: u32 = po2.parse().expect("a po2");
            let witness = std::fs::read(path).expect("a witness");
            let opts = match kind {
                "composite" => ProverOpts::composite(),
                "succinct" => ProverOpts::succinct(),
                other => panic!("no receipt kind {other}"),
            }
            .with_hashfn(hashfn.clone());
            let mut stdout = Vec::new();
            let began = Instant::now();
            let info = default_prover()
                .prove_with_ctx(env(&witness, &mut stdout, po2), &VerifierContext::default(), &elf, &opts)
                .expect("proves");
            let prove_s = began.elapsed().as_secs_f64();
            let began = Instant::now();
            let image_id = risc0_zkvm::compute_image_id(&elf).expect("an image id");
            info.receipt.verify(image_id).expect("verifies");
            let verify_s = began.elapsed().as_secs_f64();
            let bytes = bincode_size(&info.receipt);
            std::fs::write(out, serde_json::to_vec(&info.receipt).expect("encodes")).expect("saves");
            let stats = info.stats;
            println!(
                "{{\"zkvm\":\"risc0\",\"witness\":\"{path}\",\"kind\":\"{kind}\",\"hashfn\":\"{hashfn}\",\"po2\":{po2},\"segments\":{},\"total_cycles\":{},\"user_cycles\":{},\"prove_s\":{prove_s:.1},\"verify_s\":{verify_s:.2},\"seal_bytes\":{bytes}}}",
                stats.segments, stats.total_cycles, stats.user_cycles,
            );
        }
        other => panic!("no command {other}"),
    }
}

/// The receipt's seal bytes: each segment's seal for a composite receipt, the one seal of a succinct one.
fn bincode_size(receipt: &risc0_zkvm::Receipt) -> usize {
    match &receipt.inner {
        risc0_zkvm::InnerReceipt::Composite(composite) => composite.segments.iter().map(|s| s.seal.len() * 4).sum(),
        risc0_zkvm::InnerReceipt::Succinct(succinct) => succinct.seal.len() * 4,
        _ => 0,
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
