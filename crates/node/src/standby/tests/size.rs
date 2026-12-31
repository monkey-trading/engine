//! The standby's future stays small. Its callers build it by value before they box it or block on it, so its size
//! takes that much of the caller's stack, whichever branch of the caller runs. A scenario's node child runs on a test
//! thread of 2 MiB. Once this future passed 400 KiB, that thread overflowed while it ran a member.

use std::sync::Arc;

use super::*;
use crate::alerts;
use crate::metrics::Metrics;

/// The most bytes the standby's future may take. It takes about 77 KiB.
const MOST: usize = 128 * 1024;

#[test]
fn the_standby_future_takes_little_of_its_callers_stack() {
    let metrics = Arc::new(Metrics::new());
    let (_, alerts) = alerts::channel(alerts::Routes::default(), metrics.clone());
    let telemetry = crate::telemetry::Telemetry { metrics, alerts, pages_critical: false };
    // Built and never polled: only its size is read.
    let standby = crate::standby::run(dev_config(), telemetry, crate::KeyStart::default());
    let size = std::mem::size_of_val(&standby);
    assert!(size <= MOST, "the standby's future takes {size} bytes, more than {MOST}");
}
