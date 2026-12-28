//! A market's record highs and lows since its trailing stops attached, which every trailing stop of
//! the market shares, from `V96`.
//!
//! A long's trail follows the highest index mid since it attached, a short's the lowest. Each side
//! keeps a stack of entries in sequence order whose prices strictly fall (longs) or rise (shorts) from
//! the oldest to the newest, so the best since a stop attached is the price of the first entry at or
//! after the stop's `since`. A new mid that no entry holds above it pops the entries it passes and
//! takes their place in one entry, and an attach is such a mid, so a new extreme writes the market's
//! leaf once and no stop. Each entry counts the stops whose `since` it covers, and an entry no stop
//! covers is removed, so a side holds at most one entry per stop.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::tracked::{Missing, missing};
use crate::types::MarketId;

/// The entries a side holds at most, which bounds what a market's leaf commits and a new extreme merges.
pub const MAX_PEAKS_PER_SIDE: usize = 10_000;

/// One record price, and how many trailing stops of its side it is the best of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Peak {
    pub price: Fixed,
    /// The trailing stops this entry covers.
    pub stops: u32,
}

/// What a stack change did to the entries, for the index that groups stops by entry.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Merged {
    /// The new entry's `seq`.
    pub(crate) seq: u64,
    /// The `seq`s of the entries it took the place of.
    pub(crate) popped: Vec<u64>,
}

/// A market's record prices, longs' highs and shorts' lows, each side by entry `seq`: a stop attached at
/// `since` is covered by the first entry whose `seq` is at least `since`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TrailPeaks {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    highs: BTreeMap<u64, Peak>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    lows: BTreeMap<u64, Peak>,
    /// The trailing stops both sides count.
    #[serde(default, skip_serializing_if = "is_zero")]
    held: u32,
    /// The market, while a micro-step's witness leaves its peaks out: a unit that reads them then ends the step with no
    /// claim (`witness`). `None` but in a step.
    #[serde(skip)]
    elided: Option<MarketId>,
}

/// Whether `count` is zero, for the encoding to leave an empty count out.
fn is_zero(count: &u32) -> bool {
    *count == 0
}

impl TrailPeaks {
    /// Whether the market holds no trailing stop.
    pub fn is_empty(&self) -> bool {
        self.held == 0 && self.highs.is_empty() && self.lows.is_empty()
    }

    /// Whether neither side holds a record price, as peaks a witness gives by their count alone.
    pub(crate) fn is_empty_of_prices(&self) -> bool {
        self.highs.is_empty() && self.lows.is_empty()
    }

    /// The trailing stops the market holds.
    pub fn held(&self) -> u32 {
        self.held
    }

    /// The entries of the longs' side (`long`) or the shorts', by `seq`.
    pub fn side(&self, long: bool) -> &BTreeMap<u64, Peak> {
        self.check_held();
        if long { &self.highs } else { &self.lows }
    }

    fn side_mut(&mut self, long: bool) -> &mut BTreeMap<u64, Peak> {
        self.check_held();
        if long { &mut self.highs } else { &mut self.lows }
    }

    /// Both sides as held, for the state root, which writes only peaks a unit changed: empty while a witness left
    /// them out.
    pub(crate) fn sides(&self) -> (&BTreeMap<u64, Peak>, &BTreeMap<u64, Peak>) {
        (&self.highs, &self.lows)
    }

    /// Whether a micro-step's witness left these peaks out.
    pub(crate) fn is_elided(&self) -> bool {
        self.elided.is_some()
    }

    /// Leaves `market`'s peaks out, keeping the count of stops they cover, as a micro-step's witness does.
    pub(crate) fn elide(&mut self, market: MarketId) {
        self.highs.clear();
        self.lows.clear();
        self.elided = Some(market);
    }

    /// Peaks with no record price that cover `held` stops: those a micro-step's witness gives of a market only by the
    /// count its leaf commits (`witness::markets`).
    pub(crate) fn counting(held: u32) -> Self {
        Self { held, ..Self::default() }
    }

    /// Ends a step that reads peaks its witness left out.
    fn check_held(&self) {
        if let Some(market) = self.elided {
            missing(Missing::Peaks(market));
        }
    }

    /// Whether a stop can attach at `price`: the side has a place for another entry, or `price` takes the
    /// place of the newest.
    pub fn takes(&self, long: bool, price: Fixed) -> bool {
        let side = self.side(long);
        side.len() < MAX_PEAKS_PER_SIDE || side.last_key_value().is_some_and(|(_, top)| beats(long, price, top.price))
    }

    /// Takes `price` in as a new mid for a stop that attaches, covering one more stop with the entry it
    /// leaves, and returns that entry's `seq` with those it took the place of.
    pub(crate) fn attach(&mut self, long: bool, price: Fixed) -> Merged {
        self.held += 1;
        self.push(long, price, 1).expect("an attach always takes an entry")
    }

    /// Takes `price` in as a new mid, or `None` when the best of every stop of the side is as good.
    pub(crate) fn observe(&mut self, long: bool, price: Fixed) -> Option<Merged> {
        match self.side(long).last_key_value() {
            Some((_, top)) if beats(long, price, top.price) => self.push(long, price, 0),
            _ => None,
        }
    }

    /// Pops the entries `price` is at least as good as and pushes one in their place, holding their
    /// stops and `added`. An empty side takes an entry only for an added stop.
    fn push(&mut self, long: bool, price: Fixed, added: u32) -> Option<Merged> {
        let side = self.side_mut(long);
        if side.is_empty() && added == 0 {
            return None;
        }
        let seq = side.last_key_value().map_or(1, |(seq, _)| seq + 1);
        let (mut stops, mut popped) = (added, Vec::new());
        while let Some((&top_seq, top)) = side.last_key_value().filter(|(_, top)| beats(long, price, top.price)) {
            stops += top.stops;
            popped.push(top_seq);
            side.pop_last();
        }
        side.insert(seq, Peak { price, stops });
        Some(Merged { seq, popped })
    }

    /// The entry a stop attached at `since` is covered by, with its `seq`, if the side holds one.
    pub fn covering(&self, long: bool, since: u64) -> Option<(u64, Peak)> {
        self.side(long).range(since..).next().map(|(seq, peak)| (*seq, *peak))
    }

    /// The best index mid since a stop attached at `since`.
    pub fn best(&self, long: bool, since: u64) -> Option<Fixed> {
        self.covering(long, since).map(|(_, peak)| peak.price)
    }

    /// Stops covering one stop attached at `since`, removing the entry once it covers none. Returns the
    /// `seq` of the entry that covered it, or `None` when the side holds none: a stop always has one.
    pub(crate) fn release(&mut self, long: bool, since: u64) -> Option<u64> {
        let side = self.side_mut(long);
        let (&seq, peak) = side.range_mut(since..).next()?;
        peak.stops -= 1;
        if peak.stops == 0 {
            side.remove(&seq);
        }
        self.held -= 1;
        Some(seq)
    }

    /// Scales every price by `scale`, given its side. An entry whose price it cannot scale is removed
    /// with the stops it covers, which the caller removes too, and returned as its side and `seq`.
    pub(crate) fn scaled(&mut self, scale: impl Fn(bool, Fixed) -> Option<Fixed>) -> Vec<(bool, u64)> {
        self.check_held();
        let mut failed = Vec::new();
        for long in [true, false] {
            let side = self.side_mut(long);
            for (seq, peak) in std::mem::take(side) {
                match scale(long, peak.price) {
                    Some(price) => drop(side.insert(seq, Peak { price, ..peak })),
                    None => failed.push((long, seq, peak.stops)),
                }
            }
        }
        self.held -= failed.iter().map(|(_, _, stops)| stops).sum::<u32>();
        failed.into_iter().map(|(long, seq, _)| (long, seq)).collect()
    }
}

/// Whether `price` is at least as good as `held` for a stop on the side: as high for longs, as low
/// for shorts.
fn beats(long: bool, price: Fixed, held: Fixed) -> bool {
    if long { price >= held } else { price <= held }
}

#[cfg(test)]
impl TrailPeaks {
    /// Test-only: `entries` longs' entries, each covering `stops` stops, the oldest at `top` and each later one a
    /// raw unit lower, as the engine keeps them.
    pub(crate) fn spread_longs(entries: u32, stops: u32, top: Fixed) -> Self {
        let highs = (0..entries)
            .map(|at| (u64::from(at) + 1, Peak { price: top - Fixed::from_raw(i128::from(at)), stops }))
            .collect();
        TrailPeaks { highs, lows: BTreeMap::new(), held: entries * stops, elided: None }
    }
}

#[cfg(test)]
mod tests;
