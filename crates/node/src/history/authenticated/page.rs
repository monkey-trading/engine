//! This module reads one page of an account's history from the authenticated index.
//!
//! A page's `before` and `after` cursors are exclusive limits. A binary search over the list's ranks finds where
//! each limit falls, and the ranks on both sides of it are proved. The host therefore cannot hide an event at the
//! edge of a page. The page then reads consecutive ranks, newest first, and one rank more than the page holds.
//! That extra event, the lookahead, shows whether an older page follows. Every event's complete payload is
//! rebuilt, including the lookahead's.
//!
//! This module does not choose which version of the index a page reads. `history::reader` pins one complete version for
//! each read.

use anyhow::{Result, ensure};

use crate::history::authenticated::Index;
use crate::history::authenticated::blobs::read_event;
use crate::history::authenticated::lists::{metadata, row};
use crate::history::authenticated::model::{ListId, Metadata, Row, kind_id};
use crate::history::authenticated::overlay::Overlay;
use crate::history::authenticated::state::{State, checked_state};
use crate::history::{Page, PageQuery};
use crate::log::Offset;

impl Index {
    /// Returns the page that `query` asks for, in the API's existing form. The whole page is read under one
    /// complete root, which a lease pins for the read. When the index holds no list for the account and kind, the
    /// page is empty.
    /// Error cases:
    /// - the query is invalid
    /// - the query's kind is unknown
    /// - the lease on the head's root is not admitted
    /// - the storage fails
    /// - a proof of the state, a list's metadata, a rank or a chunk fails
    /// - the state, a list's metadata or a rank's header is invalid
    /// - the ranks read are out of order
    /// - a rank read crosses one of the query's cursors
    /// - a search's witnesses fail their checks, as for `Search::bound`
    /// - a payload is malformed, as `read_event` checks
    /// - a payload does not belong to the account or kind
    pub fn page(&self, query: PageQuery) -> Result<Page> {
        query.validate()?;
        let list = ListId { account: query.account, kind: query.kind.as_deref().map(kind_id).transpose()? };
        let _pin = self.store.lease(&self.head.root)?;
        let state = checked_state(&self.store, &self.head)?;
        let retained_from_ms = state.last_command.map(|_| state.horizon());
        let mut overlay = Overlay::new(&self.store, &self.head.root);
        let Some(meta) = metadata(&mut overlay, list, &state)? else {
            return Ok(Page { events: Vec::new(), next: None, retained_from_ms });
        };
        let mut search = Search { overlay, list, meta, state };
        let lo = match query.after {
            Some(after) => search.bound(after, true)?,
            None => search.meta.lo,
        };
        let hi = match query.before {
            Some(before) => search.bound(before, false)?,
            None => search.meta.hi,
        };
        let mut values: Vec<Row> = Vec::with_capacity(query.limit + 1);
        let mut rank = hi;
        while rank > lo && values.len() <= query.limit {
            rank -= 1;
            let value = search.at(rank)?;
            if let Some(newer) = values.last() {
                ensure!(value.cursor < newer.cursor && value.ts <= newer.ts, "unordered history page ranks");
            }
            ensure!(query.after.is_none_or(|after| value.cursor > after), "history rank crosses after bound");
            ensure!(query.before.is_none_or(|before| value.cursor < before), "history rank crosses before bound");
            values.push(value);
        }
        // The lookahead's payload must also be complete. A missing chunk therefore cannot turn into a false
        // `next` of `None`.
        let mut events = values
            .into_iter()
            .map(|value| {
                let event = read_event(&self.store, &self.head.root, &value)?;
                Ok(value.into_event(event))
            })
            .collect::<Result<Vec<_>>>()?;
        let next = if events.len() > query.limit {
            events.truncate(query.limit);
            events.last().map(|event| event.cursor)
        } else {
            None
        };
        Ok(Page { events, next, retained_from_ms })
    }
}

struct Search {
    overlay: Overlay,
    list: ListId,
    meta: Metadata,
    state: State,
}

impl Search {
    /// Returns the proved header at `rank`. No event's payload is read.
    /// Error cases:
    /// - the rank is outside the list
    /// - the storage or the rank's proof fails
    /// - the rank is missing
    /// - the rank's header is malformed
    /// - the rank's header is invalid for the list, as `Row::validate` checks
    fn at(&mut self, rank: u64) -> Result<Row> {
        row(&mut self.overlay, self.list, &self.meta, rank, &self.state)
    }

    /// Returns the first rank whose cursor is at or after `target`. With `skip_equal`, it returns the first rank
    /// whose cursor is after `target`. When no cursor qualifies, it returns the list's end, `meta.hi`, which holds no
    /// row.
    ///
    /// The ranks on either side of the result are read as witnesses, where those ranks exist in the list. The rank
    /// before the result must be before the target, or equal to it when `skip_equal` is set. The rank at the result
    /// must meet neither condition.
    /// Error cases:
    /// - a probed rank cannot be read, as for `at`
    /// - a witness is on the wrong side of the target
    /// - the two witnesses are out of order
    fn bound(&mut self, target: Offset, skip_equal: bool) -> Result<u64> {
        let precedes = |cursor: Offset| cursor < target || (skip_equal && cursor == target);
        let (mut lo, mut hi) = (self.meta.lo, self.meta.hi);
        while lo < hi {
            let middle = lo + (hi - lo) / 2;
            if precedes(self.at(middle)?.cursor) {
                lo = middle + 1;
            } else {
                hi = middle;
            }
        }
        let left = if lo > self.meta.lo { Some(self.at(lo - 1)?) } else { None };
        let right = if lo < self.meta.hi { Some(self.at(lo)?) } else { None };
        if let Some(left) = &left {
            ensure!(precedes(left.cursor), "history left search witness fails");
        }
        if let Some(right) = &right {
            ensure!(!precedes(right.cursor), "history right search witness fails");
        }
        if let (Some(left), Some(right)) = (left, right) {
            ensure!(left.cursor < right.cursor && left.ts <= right.ts, "unordered history search witnesses");
        }
        Ok(lo)
    }
}
