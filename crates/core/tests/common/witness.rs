//! Running a log's units from witnesses (`engine_core::witness`) beside the whole engine: one engine runs each unit
//! first, for the reads an honest side lists, and the other builds each unit's witness from its state then and runs
//! the unit whole, so the step from the witness must reach the claim the whole engine reaches.

use engine_core::Engine;
use engine_core::command::Sequenced;
use engine_core::eip712::B256;
use engine_core::machine::{Claim, CommandInput, Continuation};
use engine_core::protocol::ProtocolVersion;
use engine_core::witness::{Builder, Keep, Listed, Outcome, Witness, WitnessError, honest_lists};

/// What a unit's proof had to hand: the whole engine before it, whose tree holds the claim's root, the honest list
/// and the witness, with what the step gave.
pub struct Unit<'a> {
    pub engine: &'a Engine,
    pub input: &'a CommandInput,
    pub continuation: &'a Continuation,
    pub list: &'a [Listed],
    pub keep: &'a Keep,
    pub witness: &'a Witness,
    pub outcome: &'a Outcome,
}

/// How many units a log ran, how many of them from a witness, and how many changed custody state, which a step
/// refuses until the custody indexes are committed (#1870).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Proved {
    pub units: u64,
    pub sparse: u64,
    pub custody: u64,
}

/// Replays `log` from a fresh engine unit by unit, each unit from `V113` on also from its witness, which must reach the
/// whole engine's claim; `each` sees every unit proved before the whole engine runs it. Panics naming the seq and unit
/// of the first that does not reach it.
pub fn prove_log(log: &[Sequenced], mut each: impl FnMut(&Unit<'_>)) -> Proved {
    quiet_missing();
    let (mut lead, mut whole) = (Engine::new(), Engine::new());
    let mut proved = Proved::default();
    for sequenced in log {
        let input = CommandInput::new(sequenced.clone(), None);
        let chunked = sequenced.seq % 2 == 1;
        let init = || Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), chunked);
        let (mut ahead, mut behind) = (init(), init());
        let mut unit = 0;
        while behind.halted().is_none() {
            let at = |unit: u64| format!("seq {} unit {unit}", sequenced.seq);
            let report;
            (ahead, report) = lead.step(ahead, &input).unwrap_or_else(|e| panic!("{}: {e}", at(unit)));
            let claim = if whole.protocol_version() >= ProtocolVersion::V113 {
                whole.state_root();
                let (list, keep) = honest_lists(&whole, sequenced.ts, &report.reads);
                let lists = [list, Vec::new()];
                match Builder::new(&whole).prove(&behind, &input, lists, keep.clone()) {
                    Err(WitnessError::Custody) => {
                        proved.custody += 1;
                        None
                    }
                    Err(e) => panic!("{} ({:?}): {e}", at(unit), report.phase),
                    Ok((witness, outcome)) => {
                        // The list the builder settled on, with any account it had to add.
                        let list = witness.lists()[0].clone();
                        let unit = Unit {
                            engine: &whole,
                            input: &input,
                            continuation: &behind,
                            list: &list,
                            keep: &keep,
                            witness: &witness,
                            outcome: &outcome,
                        };
                        each(&unit);
                        proved.sparse += 1;
                        Some((outcome.claim, report.phase, outcome.continuation.clone()))
                    }
                }
            } else {
                None
            };
            behind = whole.step(behind, &input).unwrap_or_else(|e| panic!("{}: {e}", at(unit))).0;
            if let Some((claim, phase, continuation)) = claim {
                let after = Claim { root: B256::from(whole.state_root()), continuation: behind.hash() };
                assert_eq!(
                    claim.continuation,
                    after.continuation,
                    "{} ({phase:?}) from its witness reaches another continuation: {continuation:?} against {behind:?}",
                    at(unit)
                );
                assert_eq!(claim.root, after.root, "{} ({phase:?}) from its witness reaches another root", at(unit));
            }
            proved.units += 1;
            unit += 1;
        }
    }
    proved
}

/// Keeps the panics a step ends with for what its witness left out (`Missing`) off the test's output, passing every
/// other panic to the hook in place before. Test-only: the hook is the process's, and only these panics are dropped.
pub fn quiet_missing() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let earlier = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if info.payload().downcast_ref::<engine_core::witness::Missing>().is_none() {
                earlier(info);
            }
        }));
    });
}
