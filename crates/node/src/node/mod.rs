//! Node wiring: open or wait for its delivered secrets (`secrets`), obtain and attest the enclave key, the config, and
//! the API's TLS key (`keys`), wait for the vault to name the key (`registration`), recover the engine from its log and
//! the history index, then run the sequencer, ticker, price feeds, custody, trusted time check, history index, API,
//! rate-limit upkeep, monitor, and alert routing as supervised tasks, beside the metrics listener the process binds
//! once (`run`). Any task stopping stops the node. On SIGTERM or ctrl-c, every task but the sequencer is stopped; the
//! sequencer then drains what is queued and writes a final checkpoint, and the alerts already logged are delivered.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use tokio::time::timeout;

#[cfg(test)]
use crate::config::NodeConfig;
#[cfg(test)]
use crate::metrics::Metrics;
mod handover;
mod keys;
#[cfg(test)]
pub(crate) use keys::cut_against;
mod liveness;
mod shutdown;
#[cfg(test)]
pub(crate) use liveness::forget;
pub(crate) mod log_check;
pub(crate) mod marks;
pub(crate) mod member;
pub(crate) mod ready;
mod run;
mod start;
mod wind_down;
pub use run::run;
pub(crate) use run::run_with_cpu;
use start::serve_node;
mod price_feeds;
pub(crate) mod secrets;
mod ticker;
mod turn_keys;
pub use keys::{KeyStart, parse_launch_digest};
mod preflight;
pub(crate) mod recovery;
pub(crate) mod required;
#[cfg(test)]
use recovery::read_log_and_history_authorities;
mod registration;
mod release_program;
mod signer_history;
mod wiring;
pub(crate) use preflight::governance_preflight;

/// How long a start that failed with a delivered key in play stays up for its repair.
const FAILED_START_HOLD: Duration = if cfg!(test) { Duration::from_secs(5) } else { Duration::from_secs(300) };
/// How long the sequencer gets to drain and checkpoint after a shutdown signal.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);
const CHANNEL_CAPACITY: usize = 65_536;

/// Boxes the future `make` builds, in a frame of its own: a future is built by value, so one built where it
/// is boxed would leave a stack slot of its full size in the caller's frame for as long as the caller polls.
#[inline(never)]
pub(super) fn staged<'a, T, F: Future<Output = T> + 'a>(
    make: impl FnOnce() -> F,
) -> Pin<Box<dyn Future<Output = T> + 'a>> {
    Box::pin(make())
}

#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
pub(crate) mod paired_tests;
