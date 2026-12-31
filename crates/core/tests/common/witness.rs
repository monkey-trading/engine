//! Running a log's units from witnesses (`engine_core::witness`) beside the whole engine: one engine runs each unit
//! first, for the reads an honest side lists, and the other builds each unit's witness from its state then and runs
//! the unit whole, so the step from the witness must reach the claim the whole engine reaches.

use engine_core::Engine;
use engine_core::command::Sequenced;
use engine_core::eip712::B256;
use engine_core::event::Event;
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

/// What a log's proof counted: the units the log ran, those run from a witness, and those of them that moved the exit
/// terms. It also counts two kinds of unit that a step rejects. One changed custody state in protocol versions up to
/// `V118`, or started the custody indexes. The other is a unit of an activation's walks.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Proved {
    pub units: u64,
    pub sparse: u64,
    pub terms: u64,
    pub custody: u64,
    pub activation: u64,
}

/// Replays `log` from a fresh engine unit by unit, each unit from `V116` on also from its witness, which must reach the
/// whole engine's claim; `each` sees every unit proved before the whole engine runs it. Panics naming the seq and unit
/// of the first that does not reach it.
pub fn prove_log(log: &[Sequenced], mut each: impl FnMut(&Unit<'_>)) -> Proved {
    let (mut lead, mut whole) = (Engine::new(), Engine::new());
    let mut proved = Proved::default();
    for sequenced in log {
        prove_command(&mut lead, &mut whole, sequenced, sequenced.seq % 2 == 1, &mut proved, &mut each);
    }
    proved
}

/// Applies `sequenced` to `whole` unit by unit, each unit from `V116` on also from its witness, which must reach the
/// whole engine's claim; `lead`, in the state `whole` is in, runs each unit first for the reads an honest side lists.
/// Returns the command's events. Panics naming the seq and unit of the first that does not reach it.
pub fn prove_command(
    lead: &mut Engine,
    whole: &mut Engine,
    sequenced: &Sequenced,
    chunked: bool,
    proved: &mut Proved,
    each: &mut impl FnMut(&Unit<'_>),
) -> Vec<Event> {
    let input = CommandInput::new(sequenced.clone(), None);
    let init = || Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), chunked);
    let (mut ahead, mut behind) = (init(), init());
    let (mut unit, mut events) = (0, Vec::new());
    while behind.halted().is_none() {
        let at = |unit: u64| format!("seq {} unit {unit}", sequenced.seq);
        let report;
        (ahead, report) = lead.step(ahead, &input).unwrap_or_else(|e| panic!("{}: {e}", at(unit)));
        let mut terms = None;
        let claim = if whole.protocol_version() >= ProtocolVersion::V116 {
            let root = B256::from(whole.state_root());
            terms = whole.exit_terms_proof().map(|proof| proof.terms);
            // A unit that returns to a restore point reads, and is witnessed at, the state there.
            let returned = report.restored.and_then(|_| whole.return_state(&behind));
            let (stood, builder) = match &returned {
                Some(point) => (point, Builder::returning(point, root)),
                None => (&*whole, Builder::new(whole)),
            };
            let (list, keep) = honest_lists(stood, sequenced.ts, &report.reads);
            let lists = [list, Vec::new()];
            match builder.prove(&behind, &input, lists, keep.clone()) {
                Err(WitnessError::Custody) => {
                    // In protocol version `V119` and later a step proves every custody unit.
                    assert!(stood.protocol_version() < ProtocolVersion::V119, "{} refused a custody unit", at(unit));
                    proved.custody += 1;
                    None
                }
                Err(WitnessError::Activation) => {
                    proved.activation += 1;
                    None
                }
                Err(e) => panic!("{} ({:?}): {e}", at(unit), report.phase),
                Ok((witness, outcome)) => {
                    // The list the builder settled on, with any account it had to add.
                    let list = witness.lists()[0].clone();
                    let unit = Unit {
                        engine: whole,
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
        let report;
        (behind, report) = whole.step(behind, &input).unwrap_or_else(|e| panic!("{}: {e}", at(unit)));
        if let Some(kept) = report.restored {
            // The events released after the restore point are undone.
            events.truncate(kept as usize);
        }
        events.extend(report.events);
        if let Some((claim, phase, continuation)) = claim {
            let after = Claim { root: B256::from(whole.state_root()), continuation: behind.hash() };
            assert_eq!(
                claim.continuation,
                after.continuation,
                "{} ({phase:?}) from its witness reaches another continuation: {continuation:?} against {behind:?}",
                at(unit)
            );
            assert_eq!(claim.root, after.root, "{} ({phase:?}) from its witness reaches another root", at(unit));
            proved.terms += u64::from(whole.exit_terms_proof().map(|proof| proof.terms) != terms);
        }
        proved.units += 1;
        unit += 1;
    }
    events
}

/// A copy of `engine` with its derived indexes rebuilt, as a node starting from a snapshot has: the lead a unit's
/// reads are taken from beside an engine that has run since it started.
pub fn copy(engine: &Engine) -> Engine {
    let mut copy: Engine = serde_json::from_str(&serde_json::to_string(engine).expect("encodes")).expect("decodes");
    copy.rebuild_resting();
    copy.restore_indexes();
    copy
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

/// Returns `account`'s key as the engine's encoding writes it, which is also the key that a witness's header uses.
pub fn address(account: engine_core::types::AccountId) -> String {
    serde_json::to_value(account).unwrap().as_str().unwrap().to_owned()
}
