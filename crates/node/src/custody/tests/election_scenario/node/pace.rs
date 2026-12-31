//! Runs a test node's clock at the pace of real time, for a scenario whose venue feeds and watcher read that clock.

use std::time::{Duration, Instant};

use tokio::task::JoinHandle;
use tokio::time::interval;

use super::Node;
use crate::sequencer::Request;
use crate::test_support::sample_around;

/// How often the clock advances, every 50 ms.
const CLOCK_STEP: Duration = Duration::from_millis(50);
/// The number of clock steps between the trusted time samples that the sequencer and the API read, 10.
const STEPS_PER_SAMPLE: u32 = 10;

impl Node {
    /// Advances the node's clock at the pace of real time, as a node's clock runs, until the returned task is aborted.
    /// The clock advances every 50 ms, and a trusted time sample goes out every half second. A scenario whose feeds and
    /// watcher read this clock calls this function once. `advance_to` and `tick` still advance the clock from where it
    /// stands.
    pub(in super::super) fn keep_pace(&self) -> JoinHandle<()> {
        let (clock, samples, tx) = (self.clock.clone(), self.samples.clone(), self.state.tx.clone());
        tokio::spawn(async move {
            let (mut last, mut every, mut steps) = (Instant::now(), interval(CLOCK_STEP), 0u32);
            loop {
                every.tick().await;
                let by = Duration::from_millis(u64::try_from(last.elapsed().as_millis()).unwrap_or(u64::MAX));
                last += by;
                clock.advance(by);
                steps += 1;
                if steps % STEPS_PER_SAMPLE == 0 {
                    samples.send_replace(Some(sample_around(clock.as_ref())));
                    if tx.send(Request::TimeSample(sample_around(clock.as_ref()))).await.is_err() {
                        return;
                    }
                }
            }
        })
    }
}
