//! This module holds an instance that a proof owns. It covers the resource the side asks for, the wait for the
//! instance's prover to start, the instance's status, and its deletion when the proof gives it up.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use alloy::primitives::B256;
use serde_json::json;
use tokio::time::Instant;
use tracing::{Instrument, Span, info, warn};

use crate::config::Placement;
use crate::dispute::prove::cloud::api::{Api, InstanceState};
use crate::dispute::prove::cloud::{BOOT_POLL, Cloud, Inner, MAX_MARKER, STARTUP_SCRIPT, lock};

impl Cloud {
    /// Returns the instance resource named `name` that `placement` starts, running `image` on the input under
    /// `objects`, of the proof whose statement hashes to `hash`.
    pub(super) fn instance_body(
        &self,
        name: &str,
        placement: &Placement,
        (image, program): (&str, B256),
        (objects, hash): (&str, B256),
    ) -> serde_json::Value {
        let inner = &self.inner;
        let zone = &placement.zone;
        let api = inner.api.as_ref().expect("a proof is placed only with a client");
        let metadata = [
            ("startup-script", STARTUP_SCRIPT.to_owned()),
            ("engine-prover-bucket", api.bucket.clone()),
            ("engine-prover-prefix", objects.to_owned()),
            ("engine-prover-image", image.to_owned()),
            ("engine-prover-program", program.to_string()),
            ("engine-prover-gpu", placement.gpu.to_string()),
        ]
        .map(|(key, value)| json!({ "key": key, "value": value }));
        let mut body = json!({
            "name": name,
            "machineType": format!("zones/{zone}/machineTypes/{}", placement.machine_type),
            "labels": {
                "engine-prover": inner.prefix,
                "engine-prover-run": inner.run,
                "engine-prover-proof": &hex::encode(hash)[..16],
            },
            "disks": [{
                "boot": true,
                "autoDelete": true,
                "initializeParams": {
                    "sourceImage": inner.boot_image,
                    "diskSizeGb": inner.disk_gb.to_string(),
                    "diskType": format!("zones/{zone}/diskTypes/{}", inner.disk_type),
                },
            }],
            "networkInterfaces": [{
                "network": "global/networks/default",
                "accessConfigs": [{ "type": "ONE_TO_ONE_NAT", "name": "External NAT" }],
            }],
            "serviceAccounts": [{
                "email": inner.instance_service_account,
                "scopes": ["https://www.googleapis.com/auth/cloud-platform"],
            }],
            "metadata": { "items": metadata },
            "scheduling": {
                "onHostMaintenance": "TERMINATE",
                "automaticRestart": false,
                "maxRunDuration": { "seconds": inner.max_run.as_secs().to_string() },
                "instanceTerminationAction": "DELETE",
            },
        });
        if let Some(accelerator) = &placement.accelerator {
            body["guestAccelerators"] = json!([{
                "acceleratorType": format!("zones/{zone}/acceleratorTypes/{}", accelerator.kind),
                "acceleratorCount": accelerator.count,
            }]);
        }
        body
    }
}

/// An instance that a proof owns. Dropping it logs its cost and deletes it.
pub(super) struct Running {
    inner: Arc<Inner>,
    /// The index of its placement in the config.
    pub index: usize,
    pub placement: Placement,
    pub name: String,
    /// When the side asked for the instance, from which its cost counts.
    pub since: Instant,
    /// Whether the cloud created the instance.
    pub created: bool,
    /// When the side found that the instance's prover had started.
    pub started: Option<Instant>,
    /// Where the instance stood at the last read while its prover started, which a boot timeout quotes.
    pub booting: String,
}

impl Running {
    /// Returns the instance `name` in the placement at `index`, which the side is about to ask for. The proof owns it
    /// from now on.
    pub(super) fn new(inner: Arc<Inner>, index: usize, name: String) -> Self {
        let placement = inner.placements[index].clone();
        lock(&inner.owned).insert(name.clone());
        inner.asked(&name, &placement.zone);
        let booting = "the side has not read the instance yet".to_owned();
        Self { inner, index, placement, name, since: Instant::now(), created: false, started: None, booting }
    }

    /// Returns the instance's own prefix under the proof's prefix `objects`.
    pub(super) fn objects(&self, objects: &str) -> String {
        format!("{objects}/{}", self.name)
    }

    /// Records that the cloud created the instance, then waits until the instance's prover has started or the instance
    /// has reported. Its start marker or its status under its own prefix says so. A failed read is tried again at the
    /// next poll. The caller limits the wait to the boot timeout.
    /// Error cases, each returning the reason:
    /// - the instance stops or is gone before its prover starts
    pub(super) async fn until_started(&mut self, api: &Api, objects: &str) -> Result<(), String> {
        self.created = true;
        let own = self.objects(objects);
        loop {
            let marker = api.download(&format!("{own}/started"), MAX_MARKER).await;
            let reported = self.status(api, &own).await;
            if matches!(marker, Ok(Some(_))) || matches!(reported, Ok(Some(_))) {
                self.started = Some(Instant::now());
                return Ok(());
            }
            self.booting = match api.state(&self.placement.zone, &self.name).await {
                Ok(InstanceState::Starting) => "the instance was not running yet".to_owned(),
                Ok(InstanceState::Running) => "the instance ran, but its prover had not started".to_owned(),
                Ok(InstanceState::Stopped(state)) => return Err(format!("read {state} before its prover started")),
                Ok(InstanceState::Gone) => return Err("was gone before its prover started".to_owned()),
                Err(e) => format!("its last read failed: {e:#}"),
            };
            tokio::time::sleep(BOOT_POLL).await;
        }
    }

    /// Returns the status that the instance reported under its own prefix `own`, or none while it has reported none.
    /// Error cases:
    /// - the read fails, or the status is not a number
    pub(super) async fn status(&self, api: &Api, own: &str) -> anyhow::Result<Option<i32>> {
        let Some(status) = api.download(&format!("{own}/status"), MAX_MARKER).await? else { return Ok(None) };
        let code = std::str::from_utf8(&status).ok().and_then(|text| text.trim().parse().ok());
        Ok(Some(code.ok_or_else(|| anyhow::anyhow!("the status of {} is not a number", self.name))?))
    }
}

impl Drop for Running {
    /// Gives the instance up, logs what it cost once the cloud created it, and deletes it in a task of its own. When
    /// the runtime is stopping, the task may not run. The next run's sweep then deletes the instance, or the cloud does
    /// at `max_run`.
    fn drop(&mut self) {
        lock(&self.inner.owned).remove(&self.name);
        if self.created {
            let cost = self.placement.hourly_usd * self.since.elapsed().as_secs_f64() / 3_600.0;
            let booted = self.started.map(|started| started.duration_since(self.since).as_secs());
            let proving = self.started.map(|started| started.elapsed().as_secs());
            info!(
                machine_type = %self.placement.machine_type,
                zone = %self.placement.zone,
                instance = %self.name,
                booted_s = booted,
                proving_s = proving,
                cost_usd = format!("{cost:.2}"),
                "the cloud prover's instance ended"
            );
        }
        let (inner, zone, name) = (Arc::clone(&self.inner), self.placement.zone.clone(), self.name.clone());
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { remove(&inner, &zone, &name).await }.instrument(Span::current()));
        }
    }
}

/// Deletes the instance `name` in `zone`. A failed deletion pages Warning `prover_cleanup_failed`, and the next sweep
/// tries again.
async fn remove(inner: &Inner, zone: &str, name: &str) {
    let Ok(api) = &inner.api else { return };
    match api.delete(zone, name).await {
        Ok(()) => inner.forget(name),
        Err(e) => {
            inner.cleanup_failing.store(true, Ordering::Relaxed);
            warn!(
                alert = "prover_cleanup_failed",
                "deleting the cloud prover's instance {name} failed, and the next sweep tries again: {e:#}"
            );
        }
    }
}
