//! Tests of the watcher: its judgments, its walk over the vault's events, its checks against a real follower's
//! copy, what it tells the quote check, the client's v2 answers it keeps, and its config.

mod answering;
mod bucket;
mod chain;
mod check;
mod client;
mod client_checks;
mod client_held;
mod config;
mod copy;
mod evidence;
mod gap;
mod heads;
mod inputs;
mod late;
mod operator_key;
mod paced;
mod poll;
mod prove;
mod quotes;
mod read_instant;
mod short;
mod stored;
mod stream_frames;
mod submitted;
mod trickle;
