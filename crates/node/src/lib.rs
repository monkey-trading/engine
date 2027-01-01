//! The TEE-hosted node around `engine-core`: the sequencer and public log, its archive in object storage,
//! log replay, the client API with its TLS and limits, enclave attestation, delivered secrets, trusted time,
//! custody, price feeds, and the operator's metrics and alert routing; `engine admin`, the operator's client;
//! `engine ct-watch`, the Certificate Transparency watcher; `engine watch`, which replays the log against
//! the checkpoints the vault accepts; and `engine vote`, a staker's voter in the price challenges.

// `clippy.toml` confines the classical signing primitives to the hybrid signer in the crate's own
// code; its tests sign as clients, operators and other enclaves do.
#![cfg_attr(test, allow(clippy::disallowed_methods, reason = "tests sign as clients, operators and peers do"))]

mod access;
pub mod admin;
mod alerts;
mod api;
mod archive;
mod availability;
pub use archive::{LocalLog, PublishedLog};
pub(crate) mod authenticated;
mod benchmarks;
pub mod carry;
mod checkpoints;
pub use checkpoints::{ApprovalId, ApprovalStatus, LifecycleEvidence};
mod clock;
pub mod config;
pub use config::NodeConfig;
pub mod ct_watch;
mod custody;
mod daily_snapshots;
mod dispute;
pub use daily_snapshots::{LocalSnapshots, PublishedSnapshots};
mod episodes;
pub mod exit;
mod feeds;
pub mod flow_report;
pub mod guest_inputs;
mod handover;
mod history;
mod limits;
mod liveness;
pub mod log;
mod log_check;
mod log_heads;
mod metrics;
pub mod micro_steps;
mod monitor;
mod node;
pub use node::{KeyStart, parse_launch_digest, run};
mod paced;
mod price_challenges;
mod replay_audit;
mod root_worker;
mod roughtime;
mod rpc_transport;
pub use replay_audit::{
    audit, links as rebuilt_links, replay_path_with_custody, replay_ranges_with_custody, replay_signer,
};
mod secrets;
pub mod seed_relay;
pub mod sequencer;
mod sequencer_thread;
mod snapshot;
pub mod standby;
mod standby_key;
mod stats;
mod status;
mod storage;
pub use sequencer::replay::{Audited, default_jobs, replay_ranges_with_attested, replay_ranges_with_trust};
pub use sequencer::{
    replay, replay_path, replay_path_in_domain, replay_path_with_attested, replay_path_with_trust, replay_with_signer,
};
pub use sequencer_thread::run_dedicated;
mod telemetry;
pub use telemetry::{Telemetry, init_logging, init_telemetry};
mod tee;
// The core's protocol-test harness, whose launch book the node's benchmarks build on.
#[cfg(test)]
#[path = "../../core/tests/common/mod.rs"]
mod common;
// The load test of a running node on the launch book, and the load generator it starts.
#[cfg(test)]
mod load_scenario;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod test_tracing;
mod throttle;
mod tls;
mod trusted_time;
mod verify;
pub mod vote;
pub mod watch;
mod withdrawals;
pub use verify::{
    AnswerArgs, Expected as ExpectedSigner, KDS_BASE_URL, Options as VerifyOptions, PqKeyArgs, ReleaseManifest,
    SavedFrames, SentRequest, VerifiedAnswer, VerifiedAttestation, VerifiedFrames, VerifiedResponse,
    ensure_signers_verified, load_attestation, load_relayed_collateral, parse_challenge_arg, reconcile_signer,
    verify_attestation, verify_attestation_files, verify_frames_file, verify_response_files,
};

/// `engine replay --published`: checks the log at `log` against the ranges published on chain in the directory
/// `published`, as `engine watch` keeps them, and prints how many commands matched.
/// Error cases:
/// - the log or a published file cannot be read, or a command differs from the published one at its seq
pub fn check_published(log: &std::path::Path, published: &std::path::Path) -> anyhow::Result<()> {
    let compared = availability::published::check_log(log, published)?;
    println!("published on chain: {compared} commands match the ranges published");
    Ok(())
}
