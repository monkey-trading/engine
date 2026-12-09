//! The step as a RISC Zero guest: reads a witness, runs the step and commits its output, followed by
//! the cycle count at each phase's start and end.
use risc0_zkvm::guest::env;

/// Records the cycle count at each phase's start and end.
#[derive(Default)]
struct Phases(Vec<(&'static str, u64, u64)>);

impl zkreplay_step::Tracker for Phases {
    fn start(&mut self, phase: &'static str) {
        self.0.push((phase, env::cycle_count(), 0));
    }

    fn end(&mut self, phase: &'static str) {
        let last = self.0.last_mut().expect("a phase started");
        assert_eq!(last.0, phase, "phases nest one level");
        last.2 = env::cycle_count();
    }
}

fn main() {
    let mut input = Vec::new();
    std::io::Read::read_to_end(&mut env::stdin(), &mut input).expect("the witness");
    let mut phases = Phases::default();
    let output = zkreplay_step::run(&input, &mut phases);
    env::commit_slice(&output.encode());
    // The phases go to the host on stdout, outside the proven output.
    let report: String = phases.0.iter().map(|(name, start, end)| format!("phase {name} {}\n", end - start)).collect();
    std::io::Write::write_all(&mut env::stdout(), report.as_bytes()).expect("stdout");
}
