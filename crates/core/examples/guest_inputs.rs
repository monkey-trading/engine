//! Writes the replay dispute guest's input for the first micro-step of each kind of a reference log, from `V116` on,
//! each beside the statement its proof must make, computed natively (`engine_core::guest::Inputs`), for CI's guest
//! job, which runs the guest on each and holds it to that statement.
//!
//! ```text
//! cargo run -p engine-core --example guest_inputs -- <reference log> <out dir>
//! ```
//!
//! Each input goes to `<out dir>/<seq>-<unit>-<kind>.input` and its statement beside it with `.statement` added. The
//! statements bind no deployment, game or release, and each command's entry hashes in chunks, as a v2 seal's does.

use std::path::PathBuf;

use anyhow::{Context, bail};
use engine_core::command::Sequenced;
use engine_core::guest::{Binding, Inputs, Selection};
use engine_core::machine::CommandInput;
use serde::Deserialize;

/// One line of a reference log: a sequenced command and the root after it, which the inputs do not need.
#[derive(Deserialize)]
struct Entry {
    #[serde(flatten)]
    sequenced: Sequenced,
    #[serde(rename = "root")]
    _root: String,
}

/// Writes each kind's input of the reference log the first argument names into the directory the second names.
fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [log, out] = args.as_slice() else { bail!("usage: guest_inputs <reference log> <out dir>") };
    let out = PathBuf::from(out);
    std::fs::create_dir_all(&out)?;
    if std::fs::read_dir(&out)?.next().is_some() {
        bail!("{} is not empty: the inputs go into a new or empty directory", out.display());
    }
    let text = std::fs::read_to_string(log).with_context(|| format!("reading {log}"))?;
    let mut inputs = Inputs::new(Selection::EachKind);
    let mut written = 0;
    for line in text.lines() {
        let entry: Entry = serde_json::from_str(line).context("a reference log entry")?;
        let input = CommandInput::new(entry.sequenced, None);
        for step in inputs.command(&input, true, Binding::default())? {
            std::fs::write(out.join(step.name()), &step.input)?;
            std::fs::write(out.join(format!("{}.statement", step.name())), &step.statement)?;
            println!("{}", step.name());
            written += 1;
        }
    }
    inputs.finish()?;
    println!("guest inputs: {written} written to {}", out.display());
    Ok(())
}
