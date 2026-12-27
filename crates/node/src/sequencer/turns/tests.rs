//! A turn's `TurnTaken` with sealed keys: it waits for the generation the finalised schedule holds for
//! the turn, and seals the keys there first when the schedule names this release in a new one, as it
//! does for a holder returning after a turn no one took, so a restart in the turn opens them.

use super::*;

use engine_core::auth::Operator;
use engine_core::eip712::B256;

use crate::log::Assignment;
use crate::sequencer::tests::operator::{recover_turns, turn_log};
use crate::tee::keys::KeySet;
use crate::tee::sealing::MockSealer;
use crate::test_support::{classical_dev_operator, sample_around, scratch_dir};

const DIGEST: [u8; 48] = [0x11; 48];
const CONFIG: [u8; 32] = [0xc1; 32];
/// The generation the keys are sealed in from the turn this node held last.
const HELD: u64 = 3;
/// The fresh generation the schedule gives this node's next turn, after a turn its member never took.
const RETURNING: u64 = 6;

#[test]
fn a_returning_holder_seals_its_keys_in_the_turns_generation_before_taking_it() {
    let Holding { mut seq, turn, store, generations, keys_dir, .. } = holding("turn-reseal");
    // Until the schedule's generation of the turn is read, the turn waits.
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    assert_eq!(seq.engine.daily_turns().taken, None, "the turn was taken before its generation was read");

    generations.send_replace(BTreeMap::from([(turn, RETURNING)]));
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    assert_eq!(seq.engine.daily_turns().taken.map(|taken| taken.turn), Some(turn), "the turn was not taken");
    assert_eq!(store.generation(), RETURNING, "the keys were not sealed in the turn's generation");
    // A restart in the turn opens the same keys in its generation.
    let sealer = MockSealer { launch_digest: DIGEST };
    let reopened =
        KeyStore::open(&keys_dir, &sealer, CONFIG, RETURNING).unwrap().expect("the keys in the turn's generation");
    assert_eq!(reopened.keys(), store.keys());
}

#[test]
fn a_continuing_holder_takes_its_turn_in_the_generation_it_holds() {
    let Holding { mut seq, turn, store, generations, keys_dir, .. } = holding("turn-continuing");
    generations.send_replace(BTreeMap::from([(turn, HELD)]));
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    assert_eq!(seq.engine.daily_turns().taken.map(|taken| taken.turn), Some(turn), "the turn was not taken");
    assert_eq!(store.generation(), HELD);
    assert_eq!(std::fs::read_dir(&keys_dir).unwrap().count(), 1, "the keys were sealed again");
}

/// A checkpoint's assignment names the release and generation the keys are sealed in, as a v2 log head does: a release
/// the member moves to within its turn signs its own release and generation, though the turn's `TurnTaken` named the
/// first release, and the replay takes it for the turn and position the log holds.
#[test]
fn a_checkpoint_names_the_release_and_generation_the_keys_are_sealed_in() {
    let Holding { mut seq, turn, store, generations, .. } = holding("turn-assignment");
    generations.send_replace(BTreeMap::from([(turn, HELD)]));
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    let taken = seq.engine.daily_turns().taken.expect("the turn was taken");
    let at = seq.last_seq().unwrap();
    let held = Assignment { turn, position: taken.position, release: B256::repeat_byte(0x55), generation: HELD };
    assert_eq!(seq.checkpoint_v3(at, Default::default()).unwrap().assignment, held);
    let (moved, later) = (B256::repeat_byte(0x66), HELD + 4);
    let sealer = MockSealer { launch_digest: DIGEST };
    let keys = KeyStore::create(&scratch_dir("turn-assignment-later"), &sealer, CONFIG, later, store.keys()).unwrap();
    (seq.turn_release, seq.turn_sealing) =
        (Some(moved), Some(TurnSealing::new(Arc::new(keys), generations.subscribe())));
    let assignment = seq.checkpoint_v3(at, Default::default()).unwrap().assignment;
    assert_eq!(assignment, Assignment { release: moved, generation: later, ..held });
    assert!(assignment.named_by(&seq.engine), "the replay takes the moved release's assignment");
    assert!(!Assignment { turn: turn + 1, ..assignment }.named_by(&seq.engine), "the replay refuses another turn");
}

/// With the turn taken and no keys sealed for turns, as on a node whose rotation switch is off, a checkpoint names the
/// release and generation the keys are sealed in, not the release that took the turn, and the replay takes it.
#[test]
fn a_taken_turn_with_no_turn_keys_names_the_sealed_release() {
    let Holding { mut seq, turn, store, generations, .. } = holding("turn-sealed-assignment");
    generations.send_replace(BTreeMap::from([(turn, HELD)]));
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    let taken = seq.engine.daily_turns().taken.expect("the turn was taken");
    let at = seq.last_seq().unwrap();
    let later = HELD + 2;
    let sealer = MockSealer { launch_digest: DIGEST };
    let sealed = KeyStore::create(&scratch_dir("turn-sealed-later"), &sealer, CONFIG, later, store.keys()).unwrap();
    let release = B256::from(sealed.release().id());
    assert_ne!(release, taken.release, "the sealed release is not the one that took the turn");
    (seq.turn_sealing, seq.sealed_keys) = (None, Some(Arc::new(sealed)));
    let assignment = seq.checkpoint_v3(at, Default::default()).unwrap().assignment;
    assert_eq!(assignment, Assignment { turn, position: taken.position, release, generation: later });
    assert!(assignment.named_by(&seq.engine), "the replay takes the sealed release for the turn");
}

/// While no turn names this node's assignment, a checkpoint names the release and generation the keys are sealed in
/// beside no turn, so every checkpoint binds the release it was made under, and the replay takes it; with no sealed
/// keys it names none.
#[test]
fn with_no_turn_a_checkpoint_names_the_sealed_release_beside_no_turn() {
    let Holding { mut seq, store, .. } = holding("turn-none-assignment");
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    assert_eq!(seq.engine.daily_turns().taken, None, "the turn waits for its generation");
    let at = seq.last_seq().unwrap();
    assert_eq!(seq.checkpoint_v3(at, Default::default()).unwrap().assignment, Assignment::default());
    seq.sealed_keys = Some(store.clone());
    let assignment = seq.checkpoint_v3(at, Default::default()).unwrap().assignment;
    let release = B256::from(store.release().id());
    assert_eq!(assignment, Assignment { release, generation: HELD, ..Assignment::default() });
    assert!(assignment.named_by(&seq.engine), "the replay takes the release with no turn");
}

/// A v2 answer names the epoch and the turn assignment a checkpoint at the same point signs, once the turn is taken.
#[test]
fn a_v2_answer_names_the_epoch_and_assignment_a_checkpoint_signs() {
    let Holding { mut seq, turn, generations, .. } = holding("turn-history");
    generations.send_replace(BTreeMap::from([(turn, HELD)]));
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    let at = seq.last_seq().unwrap();
    let v3 = seq.checkpoint_v3(at, Default::default()).unwrap();
    let head = crate::log_heads::Head { seq: at, link: v3.prefix };
    let named = seq.history_at(head);
    assert_eq!((named.epoch, named.turn, named.position), (v3.epoch, v3.assignment.turn, v3.assignment.position));
    assert_eq!((named.turn, named.seq, named.prefix), (turn, at, v3.prefix.0), "the turn taken, at the head given");
}

/// A promoted start that continues its promotion into the same member's drawn turn publishes the
/// generation of that turn as well as the promotion's, so its first command there is its `TurnTaken`
/// before any read of the schedule's generations.
#[test]
fn a_promotion_carried_into_a_drawn_turn_takes_it_on_the_starts_generations() {
    let Holding { mut seq, turn, store, generations, .. } = holding("turn-carried");
    let promotion = crate::standby_key::chain::Promotion {
        turn: turn - 1,
        position: 1,
        signer_epoch: 2,
        generation: HELD,
        head_seq: 0,
        head_link: B256::ZERO,
        checkpoint_seq: 0,
        checkpoint_root: B256::ZERO,
        at: 0,
        block: 0,
        carried: turn,
        struck: false,
    };
    generations.send_replace(promotion.generations());
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    assert_eq!(seq.engine.daily_turns().taken.map(|taken| taken.turn), Some(turn), "the carried turn was not taken");
    assert_eq!(store.generation(), HELD);
}

#[test]
fn a_turn_whose_keys_cannot_be_sealed_in_its_generation_waits_and_retries_later() {
    let Holding { mut seq, clock, turn, store, generations, keys_dir } = holding("turn-reseal-fails");
    // A directory where the turn's generation's partial file goes makes the write fail.
    let partial = crate::tee::sealing::file_for(&keys_dir, &store.release(), RETURNING).with_extension("partial");
    std::fs::create_dir(&partial).unwrap();
    generations.send_replace(BTreeMap::from([(turn, RETURNING)]));
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    assert_eq!(seq.engine.daily_turns().taken, None, "the turn was taken with its keys unsealed in its generation");
    assert_eq!(store.generation(), HELD);

    // The disk recovers: the next command within the retry interval does not try again, a later one does.
    std::fs::remove_dir(&partial).unwrap();
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    assert_eq!(seq.engine.daily_turns().taken, None, "the seal was retried on the next command");
    clock.advance(std::time::Duration::from_millis(RESEAL_RETRY_MS as u64));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    assert_eq!(seq.engine.daily_turns().taken.map(|taken| taken.turn), Some(turn), "the seal was not retried");
    assert_eq!(store.generation(), RETURNING);
}

// ── Helpers ──

/// A node holding keys sealed in `HELD`, with trusted time, over a log that assigns its key a turn
/// it has reached.
struct Holding {
    seq: Sequencer,
    clock: Arc<crate::clock::test_clock::TestClock>,
    turn: u64,
    store: Arc<KeyStore>,
    /// The schedule's generations of this node's turns, as the sequencer reads them.
    generations: watch::Sender<BTreeMap<u64, u64>>,
    /// Where the keys are sealed.
    keys_dir: std::path::PathBuf,
}

/// `Holding`, in scratch directories for `name`.
fn holding(name: &str) -> Holding {
    let (dir, clock, turn, member) = turn_log(name);
    let keys_dir = scratch_dir(&format!("{name}-keys"));
    let sealer = MockSealer { launch_digest: DIGEST };
    let store = Arc::new(KeyStore::create(&keys_dir, &sealer, CONFIG, HELD, KeySet::generate().unwrap()).unwrap());
    let (generations, published) = watch::channel(BTreeMap::new());
    let recorded = classical_dev_operator();
    let mut seq = recover_turns(&dir, clock.clone(), Operator { address: member, ..recorded }, B256::repeat_byte(0x55));
    seq.turn_sealing = Some(TurnSealing::new(store.clone(), published));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    Holding { seq, clock, turn, store, generations, keys_dir }
}
