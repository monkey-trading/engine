//! Markouts: each fill queued, marked against the index once its horizon has passed, and folded
//! into its account's toxicity score; from `V54` as `toxicity` scores them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::Engine;
use crate::fixed::Rounding;
use crate::params::ProtocolParams;
use crate::protocol::ProtocolVersion;
use crate::tracked::Slot;
use crate::types::{AccountId, MarketId, Millis, Side};

/// Clamp on a single markout, so one wild print cannot dominate an account's toxicity score.
pub(crate) const MAX_MARKOUT_BPS: i64 = 1_000;

/// A fill waiting to be marked against the index once its horizon has passed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(crate) struct Markout {
    pub due: Millis,
    pub account: AccountId,
    pub market: MarketId,
    pub side: Side,
    /// What the markout measures the index's move from: the fill's price, and from `V54` the fill's
    /// index, so the spread paid does not enter it.
    pub price: Fixed,
    /// From `V11`, the fill's notional, which weighs its markout. Left out of the encoding while
    /// zero, as it is for fills booked before `V11`.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub notional: Fixed,
    /// From `V54`, the fill's quantity. Left out of the encoding while zero, as before `V54`.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub qty: Fixed,
    /// From `V54`, the quantity a round trip matched, as the closing fill or as the opening one,
    /// which scores nothing. Left out of the encoding while zero.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub matched: Fixed,
    /// From `V54`, the quantity the fill opened that is still open for a closing fill to match.
    /// Left out of the encoding while zero.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub open: Fixed,
    /// From `V54`, the quantity the fill closed that is still there for an opening fill to match.
    /// Left out of the encoding while zero.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub closed: Fixed,
    /// Whether this is a place a micro-step's witness leaves empty: a markout it does not give, which a unit never
    /// reads (`witness`). Never set outside a step, and never encoded.
    #[serde(skip)]
    pub(crate) elided: bool,
}

impl Slot for Markout {
    fn elided(&self) -> bool {
        self.elided
    }
}

impl Markout {
    /// The place of a markout a micro-step's witness leaves out of the queue (`witness`).
    pub(crate) fn placeholder() -> Self {
        Markout {
            due: 0,
            account: AccountId([0; 20]),
            market: 0,
            side: Side::Buy,
            price: Fixed::ZERO,
            notional: Fixed::ZERO,
            qty: Fixed::ZERO,
            matched: Fixed::ZERO,
            open: Fixed::ZERO,
            closed: Fixed::ZERO,
            elided: true,
        }
    }
}

impl Engine {
    /// From `V16`, clamps every account's toxicity history to the memory `params` weighs markouts
    /// over. A lowered memory reweighs old history at once: without the clamp, the account's next
    /// markout still weighs the history it built under the earlier memory, and caps it only then.
    /// Raising the memory clamps nothing, since history never exceeds the memory it built under.
    /// `SetToxicityNotional` lands only where no history exists to clamp: parameters without
    /// weighting predate every notional-weighted markout. Read to select first: a touched account
    /// re-encodes its leaf at the next root, so touch only what the clamp changes.
    pub(crate) fn clamp_toxicity_history(&mut self, params: &ProtocolParams) {
        if self.protocol_version >= ProtocolVersion::V16
            && let Some(memory) = params.toxicity.notional.map(|weighting| weighting.memory)
        {
            let over: Vec<_> = self
                .accounts
                .iter()
                .filter(|(_, acct)| acct.toxicity_history > memory)
                .map(|(account, _)| *account)
                .collect();
            for account in over {
                self.accounts.get_mut(&account).expect("selected above").toxicity_history = memory;
            }
        }
    }

    /// Queues a fill's markout, with the fill's notional in USD. From `V11` the notional weighs it,
    /// and it joins the queue in due order, so a shortened horizon's markouts wait behind none;
    /// before, it carries no notional and joins the back, as it always did.
    pub(crate) fn record_markout(&mut self, mut markout: Markout) {
        if self.protocol_version >= ProtocolVersion::V11 {
            return self.insert_markout(markout);
        }
        markout.notional = Fixed::ZERO;
        self.queue_markout(markout);
    }

    /// Marks every fill whose horizon has passed and folds the markout into its account's score:
    /// from `V54` as `Engine::score_toxicity` says, from `V11` as `score_markouts` says, and before
    /// it at the market's last mark, in whole bps.
    pub(crate) fn process_markouts(&mut self) {
        self.markouts_seq = self.last_seq;
        let Some(params) = &self.params else { return };
        if self.protocol_version >= ProtocolVersion::V54 {
            return self.score_toxicity();
        }
        if self.protocol_version >= ProtocolVersion::V11 {
            return self.score_markouts();
        }
        let weight = params.toxicity.ewma_weight_bps;
        while self.markouts.front().is_some_and(|markout| markout.due <= self.now) {
            let markout = self.pop_markout().expect("front exists");
            let mark = self.markets.get(&markout.market).and_then(|market| market.mark);
            let (Some(mark), Some(acct)) = (mark, self.accounts.get_mut(&markout.account)) else {
                continue;
            };
            let bps = (mark - markout.price)
                .mul_int(markout.side.sign())
                .bps_of(markout.price)
                .clamp(-MAX_MARKOUT_BPS, MAX_MARKOUT_BPS);
            acct.toxicity_bps += (bps - acct.toxicity_bps) * weight / 10_000;
        }
    }

    /// From `V11`, scores each markout that has fallen due against the index a fill in its market
    /// would take now (`tradeable_index`), and averages it into its account's score by the fill's
    /// notional (`NotionalWeighting::averaged`). A markout with no such index waits for one, and one
    /// still waiting a horizon after it fell due is dropped unscored.
    fn score_markouts(&mut self) {
        let now = self.now;
        if self.markouts.front().is_none_or(|markout| markout.due > now) {
            return;
        }
        let params = self.params.as_ref().expect("callers check params are set");
        let horizon_ms = params.toxicity.horizon_ms;
        // `V11` activates, and takes parameters, only with notional weighting.
        let weighting = params.toxicity.notional.expect("V11 parameters weigh markouts by notional");
        let mut waiting = Vec::new();
        // Each market's index, worked out once for the pass.
        let mut indexes: BTreeMap<MarketId, Option<Fixed>> = BTreeMap::new();
        while self.markouts.front().is_some_and(|markout| markout.due <= now) {
            let markout = self.pop_markout().expect("front exists");
            // An index this long after the horizon no longer measures the fill's edge.
            if now - markout.due > horizon_ms {
                continue;
            }
            let index = *indexes
                .entry(markout.market)
                .or_insert_with(|| self.tradeable_index(markout.market).map(|(index, _)| index));
            let Some(index) = index else {
                waiting.push(markout);
                continue;
            };
            if let Some(acct) = self.accounts.get_mut(&markout.account) {
                let bps = markout_bps(&markout, index);
                let history = acct.toxicity_history_under(&weighting);
                let (score, history) = weighting.averaged(acct.toxicity_score(), history, bps, markout.notional);
                acct.set_toxicity_score(score);
                acct.toxicity_history = history;
            }
        }
        // Back at the front in due order, to try again at the next command; none holds back a
        // markout behind it whose market has a price.
        waiting.into_iter().rev().for_each(|markout| self.requeue_markout(markout));
    }
}

impl Engine {
    /// Whether the last command applied reached its markout pass: a turn taken, an activation, a rejected
    /// benchmark batch or a deferred catch-up returns before it, and marks no fill.
    pub fn markouts_processed(&self) -> bool {
        self.markouts_seq.is_some() && self.markouts_seq == self.last_seq
    }

    /// The index a due markout in `market` is marked against at the last command's time, or `None` while the
    /// market cannot deal: closed, with no valid index, or without an FX price.
    pub fn markout_index(&self, market: MarketId) -> Option<Fixed> {
        self.tradeable_index(market).map(|(index, _)| index)
    }
}

/// A fill's markout against `index`, in bps of its price: positive when the index has moved in the
/// trader's favour. Rounds up, in the house's favour, and clamps to `MAX_MARKOUT_BPS` either way.
pub(crate) fn markout_bps(markout: &Markout, index: Fixed) -> Fixed {
    index_markout_bps(markout.side, markout.price, index)
}

/// The markout of a `side` fill whose price, or from `V54` index, was `base`, against `index`, as the
/// toxicity score takes it: bps of `base`, positive when the index moved in the trader's favour,
/// rounded up and clamped to `MAX_MARKOUT_BPS` either way. A reader of the public log marks fills the
/// same way (`engine flow-report`).
pub fn index_markout_bps(side: Side, base: Fixed, index: Fixed) -> Fixed {
    let max = Fixed::from_int(MAX_MARKOUT_BPS);
    (index - base).mul_int(side.sign()).mul_div(Fixed::from_int(10_000), base, Rounding::Up).clamp(-max, max)
}
