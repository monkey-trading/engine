//! From `V114`, the most every collection and string a listing, the parameters, a governance payload or a command may
//! carry: about four times the largest launch value, with room where launch uses none. One past its cap is refused
//! with a reason naming the cap and echoing none of it: a listing, notice or vote as the admin command it is
//! (`AdminCommand::check_bounds`), a price as `PricesRejected` and any other command as `InputRefused`
//! (`Command::input_breach`). The node refuses to sequence a command whose canonical encoding is over
//! `MAX_COMMAND_BYTES`. With every bound full, each leaf's encoding is bounded, which `tests.rs` checks over the
//! shape of every leaf's state and every command. The caps bound what `V114` lets in: state an earlier version
//! wrote within its own rules stays as it was, which a log's states let anyone measure.

mod admin;
mod input;

use crate::command::{Command, Sequenced};

pub(crate) use input::check_quotes;
#[cfg(feature = "bounds")]
mod schema;
#[cfg(feature = "bounds")]
pub use schema::TimeZoneName;
#[cfg(all(test, feature = "bounds"))]
mod table;
#[cfg(all(test, feature = "bounds"))]
mod tests;
#[cfg(all(test, feature = "bounds"))]
mod walk;

/// The most bytes a market's symbol takes.
pub const MAX_SYMBOL_BYTES: usize = 32;
/// The most weekly windows a market's calendar names.
pub const MAX_WEEKLY_WINDOWS: usize = 32;
/// The most closed dates a market's calendar names.
pub const MAX_CLOSED_DATES: usize = 128;
/// The most dated closures a market's calendar names.
pub const MAX_DATED_CLOSURES: usize = 128;
/// The most special sessions a market's calendar names.
pub const MAX_SPECIAL_SESSIONS: usize = 32;
/// The most bytes a time zone's IANA name takes, `America/Argentina/ComodRivadavia`: a calendar names no other zone.
pub const MAX_TIME_ZONE_BYTES: usize = 32;
/// The most margin bands a listing names.
pub const MAX_MARGIN_BANDS: usize = 16;
/// The most spread bands a listing names.
pub const MAX_SPREAD_BANDS: usize = 16;
/// The most futures contracts a listing names.
pub const MAX_FUTURES_CONTRACTS: usize = 64;
/// The most bytes a futures contract's code takes.
pub const MAX_CONTRACT_CODE_BYTES: usize = 16;
/// The most bytes a financing benchmark's name takes.
pub const MAX_BENCHMARK_NAME_BYTES: usize = 16;
/// The most benchmark names the engine keeps, its rates and its dated histories together.
pub const MAX_BENCHMARK_NAMES: usize = 64;
/// The most quote sources a market holds for each contract it prices, in its quotes and apart in its next futures
/// contract's, and the most quotes a `Prices` command carries.
pub const MAX_QUOTE_SOURCES: usize = 16;
/// The most bytes a quote source's name takes.
pub const MAX_SOURCE_NAME_BYTES: usize = 32;
/// The most stress levels the parameters name.
pub const MAX_STRESS_LEVELS: usize = 8;
/// The most toxicity score tiers the parameters name, and the most tiers of the score before `V54`.
pub const MAX_TOXICITY_TIERS: usize = 8;
/// The most offset groups the portfolio grid names.
pub const MAX_GRID_GROUPS: usize = 32;
/// The most members an offset group names.
pub const MAX_GROUP_MEMBERS: usize = 32;
/// The most bytes an offset group's name takes.
pub const MAX_GROUP_NAME_BYTES: usize = 32;
/// The most expiry kinds a binary underlying names.
pub const MAX_BINARY_EXPIRIES: usize = 4;
/// The most strike steps a binary expiry names.
pub const MAX_STRIKE_STEPS: usize = 16;
/// The most tail floors a binary underlying names.
pub const MAX_TAIL_FLOORS: usize = 16;
/// The most rows a tail floor's table of distances names, on each side.
pub const MAX_TAIL_BANDS: usize = 32;
/// The most lives a binary underlying names a volatility ratio for.
pub const MAX_VOL_RATIOS: usize = 16;
/// The hourly factors on a binary underlying's volatility level: one for each UTC hour, which its validation requires.
pub const MAX_HOUR_FACTORS: usize = 24;
/// The most bytes a command's canonical `Sequenced` encoding takes: 256 chunks of 64 KiB. The node refuses to
/// sequence a larger one, and a log entry over it is malformed. A `short-horizon` build takes 64 chunks, so the
/// largest command's input leaves room below its horizon (`machine::horizon`).
pub const MAX_COMMAND_BYTES: usize = if cfg!(feature = "short-horizon") { 4 * 1024 * 1024 } else { 16 * 1024 * 1024 };
/// The most bytes a custody or staking mirror's reference takes: a deposit receipt's, the longest, takes at most 175
/// (`DepositReceipt::reference`).
pub const MAX_REFERENCE_BYTES: usize = 256;
/// The most bytes a corporate action's id takes.
pub const MAX_CORPORATE_ID_BYTES: usize = 64;
/// The short-notice dividends kept at once: those whose ex-date opens less than seven days past.
pub const MAX_SHORT_NOTICE_DIVIDENDS: usize = 64;

/// Checks a string is within its cap, naming the cap and not the string.
/// Error cases:
/// - `value` over `most` bytes
pub(crate) fn check_bytes(what: &str, value: &str, most: usize) -> Result<(), String> {
    if value.len() > most {
        return Err(format!("{what} is over {most} bytes"));
    }
    Ok(())
}

/// Checks a collection is within its cap.
/// Error cases:
/// - `len` over `most`
pub(crate) fn check_count(what: &str, len: usize, most: usize) -> Result<(), String> {
    if len > most {
        return Err(format!("more than {most} {what}"));
    }
    Ok(())
}

/// How many bytes `value`'s JSON encoding takes, counted without writing it out.
pub fn encoded_len(value: &impl serde::Serialize) -> usize {
    let mut counter = Counter(0);
    // Every engine type encodes, and the counter refuses no write.
    serde_json::to_writer(&mut counter, value).expect("a value encodes");
    counter.0
}

/// Checks a command, sequenced at any seq and time, would take at most `MAX_COMMAND_BYTES` canonically encoded, as
/// the node does before it sequences one.
/// Error cases:
/// - the command's encoding, at the widest seq and time, over `MAX_COMMAND_BYTES`
pub fn check_command_bytes(cmd: &Command) -> Result<(), String> {
    // The widest seq and time `Sequenced` writes around the command.
    let wrapper =
        encoded_len(&Sequenced { seq: u64::MAX, ts: i64::MIN, cmd: Command::Tick }) - encoded_len(&Command::Tick);
    let bytes = encoded_len(cmd) + wrapper;
    if bytes > MAX_COMMAND_BYTES {
        return Err(format!("the command takes {bytes} bytes encoded, over {MAX_COMMAND_BYTES}"));
    }
    Ok(())
}

/// A writer that counts the bytes written to it.
struct Counter(usize);

impl std::io::Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
