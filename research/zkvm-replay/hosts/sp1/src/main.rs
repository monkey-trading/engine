//! Executes or proves the step's SP1 guest on the CPU.
//!
//! - `zkreplay-host-sp1 execute <elf> <witness> ...`: one JSON line per witness, with the cycles
//!   (RISC-V instructions), syscalls, SP1's gas and each phase's cycles.
//! - `zkreplay-host-sp1 prove <elf> <witness> <core|compressed> <proof out>`: proves and verifies, and
//!   prints the proving time and the proof's size. Run it under `/usr/bin/time -l` for peak memory.

use std::time::Instant;

use sp1_sdk::blocking::{ProveRequest, Prover, ProverClient};
use sp1_sdk::{Elf, ProvingKey, SP1Stdin};

fn stdin(path: &str) -> SP1Stdin {
    let mut stdin = SP1Stdin::new();
    stdin.write_vec(std::fs::read(path).expect("a witness"));
    stdin
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let elf: Elf = std::fs::read(&args[2]).expect("an ELF").into();
    let client = ProverClient::builder().cpu().build();
    match args[1].as_str() {
        "execute" => {
            for path in &args[3..] {
                let began = Instant::now();
                let (public, report) =
                    client.execute(elf.clone(), stdin(path)).calculate_gas(true).run().expect("the guest runs");
                let mut phases: Vec<(String, u64)> = report.cycle_tracker.clone().into_iter().collect();
                phases.sort();
                let line = format!(
                    "{{\"zkvm\":\"sp1\",\"witness\":\"{path}\",\"cycles\":{},\"syscalls\":{},\"gas\":{},\"execute_s\":{:.3},\"output\":\"{}\",\"phases\":{{{}}}}}",
                    report.total_instruction_count(),
                    report.total_syscall_count(),
                    report.gas().unwrap_or(0),
                    began.elapsed().as_secs_f64(),
                    hex(&public.to_vec()[..32]),
                    phases.iter().map(|(name, cycles)| format!("\"{name}\":{cycles}")).collect::<Vec<_>>().join(","),
                );
                println!("{line}");
            }
        }
        "prove" => {
            let (path, mode, out) = (&args[3], args[4].as_str(), &args[5]);
            let began = Instant::now();
            let pk = client.setup(elf).expect("setup");
            let setup_s = began.elapsed().as_secs_f64();
            let began = Instant::now();
            let request = client.prove(&pk, stdin(path));
            let proof = match mode {
                "core" => request.core().run(),
                "compressed" => request.compressed().run(),
                other => panic!("no mode {other}"),
            }
            .expect("proves");
            let prove_s = began.elapsed().as_secs_f64();
            let began = Instant::now();
            client.verify(&proof, pk.verifying_key(), None).expect("verifies");
            let verify_s = began.elapsed().as_secs_f64();
            proof.save(out).expect("saves");
            let bytes = std::fs::metadata(out).expect("saved").len();
            println!(
                "{{\"zkvm\":\"sp1\",\"witness\":\"{path}\",\"mode\":\"{mode}\",\"setup_s\":{setup_s:.1},\"prove_s\":{prove_s:.1},\"verify_s\":{verify_s:.2},\"proof_bytes\":{bytes}}}"
            );
        }
        other => panic!("no command {other}"),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
