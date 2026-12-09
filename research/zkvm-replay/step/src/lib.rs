//! One command's step, as a zkVM guest proves it: from the parent state root, the command and a
//! witness of the state it reads, the post-state root and the hash of the events it emits.
//!
//! The witness holds a part of the state tree (`trie`) and the engine's encoding of the entries the
//! command may read, with every entry of the remaining state. The step checks the part against the
//! parent root, checks that every leaf of the given entries is a leaf of that root, applies the
//! command with `engine-core`, writes the leaves the command changed into the part and takes its
//! root. A witness that leaves out an entry the command reads does not fail these checks: the step
//! proves the command's transition of the entries given, which is the transition of the state only
//! when no entry left out changes the result (the study's README).

pub mod trie;

use engine_core::Engine;
use engine_core::command::Sequenced;
use engine_core::eip712::B256;
use sha3::{Digest, Keccak256};
use trie::{Hash, Node};

/// What the guest makes public.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub pre_root: Hash,
    pub post_root: Hash,
    /// keccak-256 of the command's JSON encoding, as the log carries it.
    pub command: Hash,
    /// keccak-256 of the JSON encoding of the events the command emitted.
    pub events: Hash,
    pub event_count: u64,
}

impl Output {
    pub fn encode(&self) -> Vec<u8> {
        [&self.pre_root[..], &self.post_root, &self.command, &self.events, &self.event_count.to_le_bytes()].concat()
    }
}

/// The step's input.
pub struct Witness {
    pub pre_root: Hash,
    /// The sequenced command's JSON encoding.
    pub command: Vec<u8>,
    /// The engine's JSON encoding of the entries given.
    pub engine: Vec<u8>,
    pub trie: Node,
}

impl Witness {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.engine.len() + self.command.len() + 1024);
        out.extend_from_slice(&self.pre_root);
        for part in [&self.command, &self.engine] {
            out.extend_from_slice(&(part.len() as u64).to_le_bytes());
            out.extend_from_slice(part);
        }
        self.trie.encode(&mut out);
        out
    }

    pub fn decode(bytes: &[u8]) -> Witness {
        let pre_root: Hash = bytes[..32].try_into().expect("a root");
        let mut at = 32;
        let part = |at: &mut usize| {
            let len = u64::from_le_bytes(bytes[*at..*at + 8].try_into().expect("a length")) as usize;
            *at += 8;
            let part = bytes[*at..*at + len].to_vec();
            *at += len;
            part
        };
        let command = part(&mut at);
        let engine = part(&mut at);
        let trie = Node::decode(bytes, &mut at);
        Witness { pre_root, command, engine, trie }
    }
}

/// Marks the phases of a step, for a zkVM's cycle counts.
pub trait Tracker {
    fn start(&mut self, phase: &'static str);
    fn end(&mut self, phase: &'static str);
}

/// Counts nothing.
pub struct NoTracker;

impl Tracker for NoTracker {
    fn start(&mut self, _: &'static str) {}
    fn end(&mut self, _: &'static str) {}
}

fn keccak(bytes: &[u8]) -> Hash {
    Keccak256::digest(bytes).into()
}

fn phase<T>(tracker: &mut impl Tracker, name: &'static str, work: impl FnOnce() -> T) -> T {
    tracker.start(name);
    let out = work();
    tracker.end(name);
    out
}

/// Runs the step. Panics, so a guest proves nothing, where the witness does not check.
pub fn run(input: &[u8], tracker: &mut impl Tracker) -> Output {
    let Witness { pre_root, command, engine, mut trie } = phase(tracker, "witness_decode", || Witness::decode(input));
    phase(tracker, "pre_root", || assert_eq!(trie.hash(), pre_root, "the part's root is the parent root"));
    let mut engine: Engine = phase(tracker, "engine_decode", || serde_json::from_slice(&engine).expect("an engine"));
    phase(tracker, "read_leaves", || {
        for (key, value) in engine.witness_every_leaf() {
            let held = trie.get(&key.0).expect("every leaf given is on the part's paths");
            assert_eq!(held, value.map(|value| value.0), "a leaf given is the parent root's");
        }
    });
    phase(tracker, "indexes", || {
        engine.rebuild_resting();
        engine.restore_indexes();
    });
    let sequenced: Sequenced =
        phase(tracker, "command_decode", || serde_json::from_slice(&command).expect("a command"));
    let events = phase(tracker, "apply", || engine.apply(&sequenced).expect("the command applies in sequence"));
    let writes = phase(tracker, "write_leaves", || engine.witness_changed_leaves());
    let post_root = phase(tracker, "post_root", || {
        for (key, value) in &writes {
            trie.write(&key.0, value.map(|value: B256| value.0)).expect("every leaf written is on the part's paths");
        }
        trie.hash()
    });
    let events_hash = phase(tracker, "events_hash", || keccak(&serde_json::to_vec(&events).expect("events encode")));
    Output { pre_root, post_root, command: keccak(&command), events: events_hash, event_count: events.len() as u64 }
}
