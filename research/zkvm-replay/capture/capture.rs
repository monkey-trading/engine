//! Captures the commands a case times, each with the engine's encoding before it and the roots before
//! and after it, for the witness builder (`src/main.rs`). `prepare-core.sh` hooks `Harness::cmd` and
//! `Book::apply` of a copy of engine-core's test harness to `before` and `after`; `report::timed` arms
//! the hooks around the command it times, and a case's report names what it captured.
//!
//! Each capture is a directory under `$CAPTURE_DIR`, named after the case: `state.json`, the
//! engine's encoding, `command.json`, the sequenced command, and `roots.json`.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use engine_core::Engine;
use engine_core::command::Sequenced;
use engine_core::event::Event;

struct Pending {
    pre_root: [u8; 32],
    state: Vec<u8>,
    command: Vec<u8>,
}

thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
    static DONE: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

fn dir() -> Option<PathBuf> {
    std::env::var_os("CAPTURE_DIR").map(PathBuf::from)
}

pub fn arm() {
    ARMED.set(dir().is_some());
}

pub fn disarm() {
    ARMED.set(false);
}

pub fn before(engine: &mut Engine, sequenced: &Sequenced) {
    if !ARMED.get() {
        return;
    }
    let pre_root = engine.state_root();
    let state = serde_json::to_vec(engine).expect("the engine encodes");
    let command = serde_json::to_vec(sequenced).expect("the command encodes");
    PENDING.set(Some(Pending { pre_root, state, command }));
}

pub fn after(engine: &mut Engine, events: &[Event]) {
    let Some(Pending { pre_root, state, command }) = PENDING.take() else { return };
    let post_root = engine.state_root();
    let n = COUNT.get();
    COUNT.set(n + 1);
    let path = dir().expect("armed with a directory").join(format!("pending-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&path).expect("a capture directory");
    std::fs::write(path.join("state.json"), state).expect("write");
    std::fs::write(path.join("command.json"), command).expect("write");
    let roots = serde_json::json!({
        "pre_root": hex::encode(pre_root),
        "post_root": hex::encode(post_root),
        "events": events.len(),
    });
    std::fs::write(path.join("roots.json"), roots.to_string()).expect("write");
    DONE.with_borrow_mut(|done| done.push(path));
}

/// Names the captures since the last report after `case`, numbering them when there are several.
pub fn name(case: &str) {
    let done = DONE.with_borrow_mut(std::mem::take);
    let several = done.len() > 1;
    for (i, path) in done.into_iter().enumerate() {
        let name = if several { format!("{case}-{i}") } else { case.to_string() };
        let to = path.with_file_name(name);
        let _ = std::fs::remove_dir_all(&to);
        std::fs::rename(&path, &to).expect("rename a capture");
    }
}
