//! The step as an SP1 guest: reads a witness, runs the step and commits its output.
#![no_main]
sp1_zkvm::entrypoint!(main);

/// Reports each phase's cycles in the executor's report.
struct Phases;

impl zkreplay_step::Tracker for Phases {
    fn start(&mut self, phase: &'static str) {
        println!("cycle-tracker-report-start: {phase}");
    }

    fn end(&mut self, phase: &'static str) {
        println!("cycle-tracker-report-end: {phase}");
    }
}

pub fn main() {
    let input = sp1_zkvm::io::read_vec();
    let output = zkreplay_step::run(&input, &mut Phases);
    sp1_zkvm::io::commit_slice(&output.encode());
}
