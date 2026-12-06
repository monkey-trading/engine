//! The alert routing of an operator worker, a process of its own.

use anyhow::Context;

use crate::alerts::{Router, Routing};
use crate::config::NodeConfig;

/// Starts a worker's alert routing, with an outbox in the node's outbox directory's name with `-<worker>`
/// added (`benchmark-worker`, `binary-vol-worker`), which has to exist or be creatable on the worker's own host.
/// Error cases:
/// - `alerts.outbox.dir` names no directory
/// - routing cannot start; the durable outbox at the named path must be creatable and writable,
///   though a failure naming the path can also come from deeper routing setup
pub(super) async fn worker_routing(alerts: Router, cfg: &NodeConfig, worker: &str) -> anyhow::Result<Routing> {
    let mut outbox = cfg.alerts.outbox.clone();
    let name = outbox.dir.file_name().context("alerts.outbox.dir names no directory")?.to_string_lossy();
    outbox.dir = outbox.dir.with_file_name(format!("{name}-{worker}"));
    alerts.spawn(cfg.alerts.episode_quiet, &outbox).await.with_context(|| {
        format!(
            "starting the {worker}'s alert routing; its durable outbox at {} must be creatable \
             and writable",
            outbox.dir.display()
        )
    })
}
