//! What the log's journal entries add to it (`log::journal`): its bytes a day of launch flow and of ten times it, with
//! and without the `pq` seals, the journal MACs and the `signer` entries. The generator flushes a batch every
//! `FLUSH_EVERY` commands and seals at its flushes, where a node at launch flow makes almost every command a batch of
//! its own and seals once a second, so the figures take each entry's measured size at the node's rates: a seal and a
//! signer entry's share of a segment a second, and a MAC at most every command.

use std::io::BufRead;
use std::path::Path;

use super::{DAY_SECS, Day};

/// The count and bytes of one kind of line.
#[derive(Clone, Copy, Debug, Default)]
struct Lines {
    count: u64,
    bytes: u64,
}

impl Lines {
    fn add(&mut self, bytes: usize) {
        self.count += 1;
        self.bytes += bytes as u64;
    }

    /// The mean line's bytes.
    fn mean(self) -> f64 {
        self.bytes as f64 / self.count.max(1) as f64
    }
}

/// The journal's lines in a range of a log.
#[derive(Debug, Default)]
struct Journal {
    pq: Lines,
    mac: Lines,
    signer: Lines,
}

/// The journal's lines in the log at `dir` after the entries at `after` through those at `through`.
fn read(dir: &Path, (after, through): (u64, u64)) -> Journal {
    let mut journal = Journal::default();
    let mut seq = 0u64;
    for (_, path) in crate::log::list_segments(dir).expect("the log's segments") {
        let file = std::io::BufReader::new(std::fs::File::open(&path).expect("a segment opens"));
        for line in file.split(b'\n') {
            let line = line.expect("a segment reads");
            if let Some(rest) = line.strip_prefix(br#"{"entry":"command","seq":"#) {
                let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
                seq = std::str::from_utf8(&rest[..digits]).ok().and_then(|n| n.parse().ok()).unwrap_or(seq);
            }
            if seq > through {
                return journal;
            }
            if seq <= after {
                continue;
            }
            let bytes = line.len() + 1;
            if line.starts_with(br#"{"entry":"pq","#) {
                journal.pq.add(bytes);
            } else if line.starts_with(br#"{"entry":"mac","#) {
                journal.mac.add(bytes);
            } else if line.starts_with(br#"{"entry":"signer","#) {
                journal.signer.add(bytes);
            }
        }
    }
    journal
}

/// Prints the log's bytes a day of each flow in `days`, the log at `dir`, with and without the journal, at the node's
/// rates: a seal a second, a signer entry a segment of `segment_commands`, and a MAC at most every command.
pub(super) fn print_growth(days: &[Day], dir: &Path, segment_commands: u64) {
    let launch: Vec<&Day> = days.iter().filter(|day| day.multiple == 1.0).collect();
    let (Some(first), Some(last)) = (launch.first(), launch.last()) else { return };
    let journal = read(dir, (first.seq - first.commands, last.seq));
    let (pq, mac, signer) = (journal.pq.mean(), journal.mac.mean(), journal.signer.mean());
    println!(
        "RECOVERY journal pq_seals={} pq_line_bytes={pq:.0} macs={} mac_line_bytes={mac:.0} signer_entries={} \
         signer_line_bytes={signer:.0}",
        journal.pq.count, journal.mac.count, journal.signer.count
    );
    let written = journal.pq.bytes + journal.mac.bytes + journal.signer.bytes;
    let (commands, bytes) = launch.iter().fold((0, 0), |(c, b), day| (c + day.commands, b + day.bytes));
    let per_command = bytes.saturating_sub(written) as f64 / commands.max(1) as f64;
    for multiple in [1.0, 10.0] {
        let flow: Vec<&Day> = days.iter().filter(|day| day.multiple == multiple).collect();
        let (commands, secs) = flow.iter().fold((0, 0), |(c, s), day| (c + day.commands, s + day.sequenced.secs));
        if secs == 0 {
            continue;
        }
        let commands_a_day = commands as f64 * DAY_SECS as f64 / secs as f64;
        let without = commands_a_day * per_command;
        let seals = DAY_SECS as f64 * pq;
        let signers = commands_a_day / segment_commands as f64 * signer;
        let macs = commands_a_day * mac;
        let with = without + seals + signers + macs;
        println!(
            "RECOVERY journal_growth flow={multiple}x commands_a_day={commands_a_day:.0} bytes_a_day_without={without:.0} \
             pq_bytes_a_day={seals:.0} signer_bytes_a_day={signers:.0} mac_bytes_a_day_at_most={macs:.0} \
             bytes_a_day_with={with:.0} growth_pct={:.1}",
            (with / without.max(1.0) - 1.0) * 100.0
        );
    }
}

/// About what a checkpoint's wait for its root may reach before a paced checkpoint is deferred (`roots::ROOT_BOUND`,
/// about 25 ms on CI).
const ROOT_WAIT_MS: f64 = 25.0;

/// Prints how long each checkpoint waited on its seal past its root, `checkpoints`, against the root's own bound: the
/// seal signs while the root is computed, so a wait is the signing the root did not cover; and how long each clean
/// seal held the batches after its command, `holds` (`journal::hold`): what those batches' sync waits, every
/// `CLEAN_INTERVAL` under flow, while prices are stamped on.
pub(super) fn print_seal_waits(checkpoints: &[std::time::Duration], holds: &[std::time::Duration]) {
    for (name, waits) in [("checkpoint_seal_wait", checkpoints), ("clean_seal_hold", holds)] {
        let mut ms: Vec<f64> = waits.iter().map(|wait| wait.as_secs_f64() * 1_000.0).collect();
        ms.sort_by(f64::total_cmp);
        let at = |share: f64| ms.get(((ms.len() as f64 - 1.0) * share).round() as usize).copied().unwrap_or(0.0);
        let max = ms.last().copied().unwrap_or(0.0);
        println!(
            "RECOVERY {name} count={} p50_ms={:.3} p99_ms={:.3} max_ms={max:.3} root_bound_ms={ROOT_WAIT_MS}",
            ms.len(),
            at(0.5),
            at(0.99),
        );
    }
}
