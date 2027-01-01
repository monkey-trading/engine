//! This module is the cloud backend's sweep, which deletes the instances with the side's prefix that no proof of this
//! run owns. That covers an instance that a stopped run left, and one whose deletion failed.

use std::sync::atomic::Ordering;

use anyhow::ensure;
use tracing::{info, warn};

use crate::dispute::prove::cloud::api::Api;
use crate::dispute::prove::cloud::{Cloud, Inner, SWEEP_INTERVAL, lock};

impl Cloud {
    /// Deletes each instance with the side's prefix that no proof of this run owns, at once and then every five
    /// minutes, for the life of the process. A pass that fails pages Warning `prover_cleanup_failed`. The next pass
    /// that deletes every instance it means to resolves the page.
    pub(crate) async fn sweep(self) {
        let Ok(api) = &self.inner.api else { return };
        loop {
            match self.sweep_once(api).await {
                Ok(_) => {
                    if self.inner.cleanup_failing.swap(false, Ordering::Relaxed) {
                        info!(alert_resolved = "prover_cleanup_failed", "every cloud prover instance is owned again");
                    }
                }
                Err(e) => {
                    self.inner.cleanup_failing.store(true, Ordering::Relaxed);
                    warn!(
                        alert = "prover_cleanup_failed",
                        "the cloud prover cannot delete its instances that no proof owns, and tries again in five \
                         minutes: {e:#}"
                    );
                }
            }
            tokio::time::sleep(SWEEP_INTERVAL).await;
        }
    }

    /// Deletes once each instance with the side's prefix that no proof of this run owns, in any zone, and returns how
    /// many it deleted.
    /// Error cases:
    /// - the list fails, or a deletion fails
    pub(super) async fn sweep_once(&self, api: &Api) -> anyhow::Result<usize> {
        let inner = &self.inner;
        let listed = api.labelled(&inner.prefix).await?;
        // A proof owns its instance from before it asks for it until it gives it up. So an instance of this run that
        // the list found, and that `owned` does not hold, has no proof. A proof adds its instance's name to `owned`
        // before `asked`, so every name read here from `asked` that a proof still owns is in `owned` too.
        let asked: Vec<String> = lock(&inner.asked).keys().cloned().collect();
        let owned = lock(&inner.owned).clone();
        let (mut deleted, mut failures) = (0, Vec::new());
        for instance in &listed {
            // Only the cloud applies the list's filter, so an instance of another side's prefix is passed over here too.
            if instance.prefix != inner.prefix || (instance.run == inner.run && owned.contains(&instance.name)) {
                continue;
            }
            match api.delete(&instance.zone, &instance.name).await {
                Ok(()) => {
                    info!(
                        instance = %instance.name,
                        zone = %instance.zone,
                        run = %instance.run,
                        "deleted a cloud prover instance that no proof owns"
                    );
                    inner.forget(&instance.name);
                    deleted += 1;
                }
                Err(e) => failures.push(format!("{e:#}")),
            }
        }
        // An instance this run asked for that the list does not find is gone, unless a proof owns it and its insertion
        // is still under way.
        let gone = asked.iter().filter(|name| !owned.contains(*name));
        gone.filter(|name| !listed.iter().any(|instance| &instance.name == *name)).for_each(|name| inner.forget(name));
        ensure!(failures.is_empty(), "{}", failures.join("; "));
        Ok(deleted)
    }
}

impl Inner {
    /// Records that this run asked for the instance `name` in `zone`, and counts it.
    pub(super) fn asked(&self, name: &str, zone: &str) {
        let mut asked = lock(&self.asked);
        asked.insert(name.to_owned(), zone.to_owned());
        self.instances.set(i64::try_from(asked.len()).unwrap_or(i64::MAX));
    }

    /// Records that the instance `name` is gone, and no longer counts it.
    pub(super) fn forget(&self, name: &str) {
        let mut asked = lock(&self.asked);
        asked.remove(name);
        self.instances.set(i64::try_from(asked.len()).unwrap_or(i64::MAX));
    }
}
