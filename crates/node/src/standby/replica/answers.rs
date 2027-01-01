//! The copy a follower hands the availability responder, for as long as the follower holds it open.

use super::Follower;
use crate::availability::{Feed, HandedLog, LogSource};

impl Follower {
    /// Hands this copy to the availability responder through `feed`, as a copy, unless it has already. The responder
    /// answers from it until the follower closes, which takes it back, so no closed or cut copy is answered from.
    pub(crate) fn answer_availability(&mut self, feed: &Feed) {
        if self.availability.is_none() {
            let log = LogSource::copy(self.dir.clone(), self.manifest.clone());
            self.availability = Some(HandedLog::new(feed, log));
        }
    }
}
